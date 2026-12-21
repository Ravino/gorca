#!/usr/bin/env python3
"""M19-4..M19-12 evidence runner for Block 0.5.0.

Runs the private-session N2 harness, the deterministic GAK1 fuzz target, the in-process gate
measurements (M19-4/M19-5/M19-6/M19-7), the semantic/config/connector/xtask suites, and writes
a single `gates-result.json` plus one log per step under a unique run directory. Nothing is
overwritten; results stay beside the run logs for the reviewer to inspect.
"""
import argparse
import datetime
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import write_result  # noqa: E402

ROOT = HERE.parents[2]
GATE_LINE = re.compile(r"^GATE_M19_(\w+) (.+)$", re.M)


def utc():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def cargo_args(profile):
    return ["--release"] if profile == "release" else []


def run_step(name, cmd, timeout, env_extra=None):
    log_path = RUN_DIR / f"{name}.log"
    started = time.monotonic()
    env = os.environ.copy()
    if env_extra:
        env.update({k: str(v) for k, v in env_extra.items()})
    timed_out = False
    try:
        with open(log_path, "w", encoding="utf-8") as out:
            proc = subprocess.run(
                cmd,
                cwd=str(ROOT),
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
    elapsed = time.monotonic() - started
    print(f"[gates] {name}: exit={exit_code} elapsed={elapsed:.2f}s log={log_path}")
    return {
        "name": name,
        "cmd": cmd,
        "exit_code": exit_code,
        "timeout": timed_out,
        "elapsed_s": round(elapsed, 3),
        "log": str(log_path),
    }


def log_info(log):
    tests, summary, skip_lines = write_result.parse_log(str(log))
    return tests, summary, skip_lines


def find_gates(log, gate_id):
    text = Path(log).read_text(encoding="utf-8", errors="replace")
    out = []
    marker = f"GATE_M19_{gate_id} "
    # With --nocapture, cargo prints the test name and ``... `` before the test's stdout,
    # so the marker can share the ``test <name> ... GATE_M19_N {json}`` line.
    for line in text.splitlines():
        idx = line.find(marker)
        if idx < 0:
            continue
        rest = line[idx + len(marker) :].strip()
        end = rest.rfind("}")
        if end >= 0:
            rest = rest[: end + 1]
        try:
            out.append(json.loads(rest))
        except json.JSONDecodeError:
            pass
    return out


def gate_status(pass_ok, partial_ok=False, reason=None, data=None):
    if pass_ok:
        status = "pass"
    elif partial_ok:
        status = "partial"
    else:
        status = "fail"
    out = {"status": status}
    if reason:
        out["reason"] = reason
    if data is not None:
        out["measurements"] = data
    return out


def main():
    global RUN_DIR
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--profile", choices=["debug", "release"], default="debug")
    ap.add_argument("--quick", action="store_true")
    args = ap.parse_args()
    RUN_DIR = Path(args.run_dir).resolve()
    RUN_DIR.mkdir(parents=True, exist_ok=True)
    profile = args.profile
    quick = args.quick
    prof_args = cargo_args(profile)
    started_utc = utc()
    steps = {}
    gates = {}

    # M19-1: dependency isolation.
    steps["xtask_tests"] = run_step(
        "xtask_tests",
        ["cargo", "test"] + prof_args + ["-p", "xtask"],
        600,
    )
    xtask_tests, xtask_summary, _ = log_info(steps["xtask_tests"]["log"])
    lock_text = (ROOT / "Cargo.lock").read_text(encoding="utf-8", errors="replace")
    lock_accesskit = sorted(
        set(
            m
            for m in re.findall(r'^name = "([^"]*accesskit[^"]*)"', lock_text, re.M)
            if not m.startswith("gorca-")
        )
    )
    m19_1_ok = (
        steps["xtask_tests"]["exit_code"] == 0
        and xtask_summary is not None
        and xtask_summary["failed"] == 0
        and any("accesskit" in n for n in xtask_tests)
        and not lock_accesskit
    )
    gates["M19-1"] = {
        "title": "Core dependency isolation",
        **gate_status(
            m19_1_ok,
            reason=None if m19_1_ok else "xtask deps proof or Cargo.lock check failed",
            data={
                "xtask_summary": xtask_summary,
                "xtask_deps_tests": {
                    k: v for k, v in xtask_tests.items() if "deps" in k
                },
                "cargo_lock_accesskit_packages": lock_accesskit,
                "log": steps["xtask_tests"]["log"],
            },
        ),
    }

    # M19-2: N2 private-session dual exposure.
    n2_dir = RUN_DIR / "n2"
    n2_evidence = n2_dir / "evidence"
    steps["n2"] = run_step(
        "n2_driver",
        [str(ROOT / "tests/harness/accesskit/run_n2.sh")],
        900,
        env_extra={
            "GORCA_AK_N2_DIR": n2_dir,
            "GORCA_AK_EVIDENCE_DIR": n2_evidence,
            "GORCA_AK_N2_RESULT_JSON": n2_dir / "n2-result.json",
            "GORCA_AK_PROFILE": profile,
        },
    )
    n2_result_path = n2_dir / "n2-result.json"
    n2_result = None
    if n2_result_path.exists():
        n2_result = json.loads(n2_result_path.read_text(encoding="utf-8"))
    n2_log = n2_dir / "n2.log"
    n2_text = n2_log.read_text(encoding="utf-8", errors="replace") if n2_log.exists() else ""
    combos = re.findall(
        r"M19-2 N2 prefer=(\w+) order=(\w+) pid=\d+ apps=1 moves=20 utterances=20 duplicates=0 owner=(\w+)",
        n2_text,
    )
    combo_ok = len(combos) == 4 and all(
        (pref == "atspi" and owner == "Atspi")
        or (pref == "accesskit" and owner == "AccessKit")
        for pref, _order, owner in combos
    )
    n2_ok = (
        steps["n2"]["exit_code"] == 0
        and n2_result is not None
        and n2_result.get("status") == "PASS"
        and combo_ok
    )
    gates["M19-2"] = {
        "title": "N2 dual exposure (private session)",
        **gate_status(
            n2_ok,
            reason=None
            if n2_ok
            else (
                n2_result.get("skip_reasons") if n2_result else ["N2 result JSON missing"]
            ),
            data={
                "combos": [
                    {"prefer": p, "order": o, "owner": owner}
                    for p, o, owner in combos
                ],
                "n2_result": str(n2_result_path) if n2_result_path.exists() else None,
                "tests": n2_result.get("tests") if n2_result else None,
                "artifacts": n2_result.get("artifacts") if n2_result else None,
                "evidence_dir": str(n2_evidence),
                "log": str(n2_log),
            },
        ),
    }
    n2_tests = n2_result.get("tests", {}) if n2_result else {}

    # M19-3: arbitration + connector suites.
    steps["connector_api"] = run_step(
        "connector_api",
        ["cargo", "test"] + prof_args + ["-p", "gorca-connector-api"],
        600,
    )
    steps["connector_accesskit"] = run_step(
        "connector_accesskit",
        ["cargo", "test"] + prof_args + ["-p", "gorca-connector-accesskit"],
        600,
    )
    steps["acceptance"] = run_step(
        "acceptance",
        ["cargo", "test"] + prof_args
        + ["-p", "gorca-testkit", "--test", "accesskit_acceptance"]
        + ["--", "--nocapture", "--test-threads=1"],
        600,
    )
    acc_tests, acc_summary, _ = log_info(steps["acceptance"]["log"])
    ca_summary = log_info(steps["connector_api"]["log"])[1]
    cak_summary = log_info(steps["connector_accesskit"]["log"])[1]
    arbitration_tests = [
        "dual_exposure_is_read_once_in_all_preference_and_order_combinations",
        "preemption_retires_the_old_actor_retries_after_retire_and_shutdown_cancels_sessions",
        "unverified_accesskit_is_refused_default_and_accepted_when_preferred",
        "web_app_claims_are_refused_for_accesskit_under_both_preferences",
    ]
    m19_3_ok = (
        steps["connector_api"]["exit_code"] == 0
        and ca_summary is not None
        and ca_summary["failed"] == 0
        and steps["connector_accesskit"]["exit_code"] == 0
        and cak_summary is not None
        and cak_summary["failed"] == 0
        and all(acc_tests.get(n, {}).get("status") == "PASS" for n in arbitration_tests)
    )
    gates["M19-3"] = {
        "title": "Arbitration table",
        **gate_status(
            m19_3_ok,
            reason=None if m19_3_ok else "arbitration/connector/acceptance tests failed",
            data={
                "connector_api_summary": ca_summary,
                "connector_accesskit_summary": cak_summary,
                "acceptance_tests": acc_tests,
                "logs": [
                    steps["connector_api"]["log"],
                    steps["connector_accesskit"]["log"],
                    steps["acceptance"]["log"],
                ],
            },
        ),
    }

    # M19-4..M19-7: measurements from the dedicated gate test binary.
    gate_env = {}
    if quick:
        gate_env["GORCA_AK_CHURN_SECS"] = "5"
        gate_env["GORCA_AK_STORM_SECS"] = "5"
    else:
        gate_env["GORCA_AK_CHURN_SECS"] = "60"
        gate_env["GORCA_AK_STORM_SECS"] = "60"

    def run_measurement(gate_id, test_name, timeout, env_extra=None):
        step = run_step(
            f"m19_{gate_id}",
            ["cargo", "test"] + prof_args
            + ["-p", "gorca-testkit", "--test", "accesskit_gates", test_name]
            + ["--", "--ignored", "--nocapture", "--test-threads=1"],
            timeout,
            env_extra=env_extra,
        )
        steps[f"m19_{gate_id}"] = step
        values = find_gates(step["log"], gate_id)
        return step, (values[-1] if values else None)

    # M19-4: C-1/C-2/local query.
    step4, m4 = run_measurement("4", "gate_m19_4", 300)
    if m4 is not None:
        local_limit = 1.0 if profile == "debug" else 0.2
        m4_ok = (
            step4["exit_code"] == 0
            and m4["c1_push_p99_us"] < 1.0
            and m4["c2_errors"] == 0
            and m4["c2_within_deadline_plus_5ms"] is True
            and m4["local_query_p99_ms"] <= local_limit
        )
        reason4 = None if m4_ok else "M19-4 threshold exceeded"
    else:
        m4_ok = False
        reason4 = "measurement missing"
    gates["M19-4"] = {
        "title": "C-1/C-2 (push, deadlines, local query)",
        **gate_status(
            m4_ok,
            reason=reason4,
            data={
                **(m4 or {}),
                "profile": profile,
                "gates": {
                    "c1_push_p99_us_lt": 1.0,
                    "local_query_p99_ms_le": 1.0 if profile == "debug" else 0.2,
                    "c2_reply_le_deadline_plus_5ms": True,
                },
                "log": step4["log"],
            },
        ),
    }

    # M19-5: update apply (JSON decode included and excluded).
    step5, m5 = run_measurement("5", "gate_m19_5", 300)
    if m5 is not None:
        m5_ok = (
            step5["exit_code"] == 0
            and m5["incremental_total_ms_p99"] <= 2.0
            and m5["incremental_apply_ms_p99"] <= 2.0
            and m5["full_20k_total_ms_max"] <= 100.0
            and m5["full_20k_apply_ms_max"] <= 100.0
        )
        reason5 = None if m5_ok else "M19-5 update-apply threshold exceeded"
    else:
        m5_ok = False
        reason5 = "measurement missing"
    gates["M19-5"] = {
        "title": "Update apply (10k/20k reference)",
        **gate_status(
            m5_ok,
            reason=reason5,
            data={
                **(m5 or {}),
                "gates": {
                    "incremental_p99_ms_le": 2.0,
                    "full_20k_ms_le": 100.0,
                },
                "log": step5["log"],
            },
        ),
    }

    # M19-6: memory and churn.
    step6, m6 = run_measurement("6", "gate_m19_6", 600, gate_env)
    if m6 is not None:
        m6_ok_values = m6["rss_delta_mib"] <= 32.0 and m6["churn_growth_mib"] <= 8.0
        m6_full = m6.get("churn_elapsed_s", m6["churn_secs"]) >= 60
        if m6_ok_values and m6_full:
            m6_status, m6_reason = "pass", None
        elif m6_ok_values and not m6_full:
            m6_status, m6_reason = "partial", "quick run: churn < 60 s"
        else:
            m6_status, m6_reason = "fail", "M19-6 memory/churn threshold exceeded"
        gates["M19-6"] = {
            "title": "Memory (10k tree + snapshot cache, churn)",
            "status": m6_status,
            **({"reason": m6_reason} if m6_reason else {}),
            "measurements": {
                **m6,
                "gates": {
                    "rss_delta_mib_le": 32.0,
                    "churn_growth_mib_le": 8.0,
                    "churn_elapsed_s_ge": 60,
                },
                "log": step6["log"],
            },
        }
    else:
        gates["M19-6"] = {"title": "Memory", "status": "fail", "reason": "measurement missing", "log": step6["log"]}

    # M19-7: storm.
    step7, m7 = run_measurement("7", "gate_m19_7", 600, gate_env)
    if m7 is not None:
        m7_ok_values = (
            m7["rate_updates_per_s"] >= 9900.0
            and m7["focus_lost"] == 0
            and m7["other_app_errors"] == 0
            and m7.get("other_app_idle_errors", 0) == 0
            and m7["updates_invalid"] == 0
            and m7["protocol_errors"] == 0
            and m7["session_panics"] == 0
            and m7.get("ingress_pushed", 0) > 0
            and m7.get("ingress_coalesced", 0) > 0
            and m7.get("ingress_announcements_dropped", 0) == 0
        )
        m7_full = m7["elapsed_s"] >= 59.5
        if m7_ok_values and m7_full:
            m7_status, m7_reason = "pass", None
        elif m7_ok_values and not m7_full:
            m7_status, m7_reason = "partial", "quick run: storm < 60 s"
        else:
            m7_status, m7_reason = "fail", "M19-7 storm threshold exceeded"
        gates["M19-7"] = {
            "title": "Event storm (10k updates/s, 60 s)",
            "status": m7_status,
            **({"reason": m7_reason} if m7_reason else {}),
            "measurements": {
                **m7,
                "gates": {
                    "rate_updates_per_s_ge": 9900.0,
                    "focus_lost_eq": 0,
                    "other_app_errors_eq": 0,
                    "other_app_idle_errors_eq": 0,
                    "ingress_pushed_gt": 0,
                    "ingress_coalesced_gt": 0,
                    "ingress_announcements_dropped_eq": 0,
                    "storm_secs_ge": 60,
                },
                "log": step7["log"],
            },
        }
    else:
        gates["M19-7"] = {"title": "Event storm", "status": "fail", "reason": "measurement missing", "log": step7["log"]}

    # M19-8: deterministic fuzz target (10k mutated frames + 1k invalid trees).
    fuzz_dir = RUN_DIR / "fuzz"
    steps["fuzz"] = run_step(
        "fuzz_driver",
        [str(ROOT / "tests/harness/accesskit/run_fuzz.sh")],
        600,
        env_extra={
            "GORCA_AK_FUZZ_DIR": fuzz_dir,
            "GORCA_AK_FUZZ_SECS": "2" if quick else "10",
            "GORCA_AK_PROFILE": profile,
        },
    )
    fuzz_metrics_path = fuzz_dir / "fuzz-result.json"
    fuzz_cargo_path = fuzz_dir / "fuzz-cargo-result.json"
    fuzz_metrics = None
    fuzz_cargo = None
    if fuzz_metrics_path.exists():
        fuzz_metrics = json.loads(fuzz_metrics_path.read_text(encoding="utf-8"))
    if fuzz_cargo_path.exists():
        fuzz_cargo = json.loads(fuzz_cargo_path.read_text(encoding="utf-8"))
    m19_8_ok = (
        steps["fuzz"]["exit_code"] == 0
        and fuzz_cargo is not None
        and fuzz_cargo.get("status") == "PASS"
        and fuzz_metrics is not None
        and fuzz_metrics.get("panics") == 0
        and fuzz_metrics.get("crashes") == 0
        and fuzz_metrics.get("frames", 0) >= 10000
        and fuzz_metrics.get("invalid_trees", 0) >= 1000
        and fuzz_metrics.get("invalid_trees_rejected") == 1000
    )
    gates["M19-8"] = {
        "title": "Malformed/bounds fuzz target",
        **gate_status(
            m19_8_ok,
            reason=None if m19_8_ok else "fuzz target failed or missing",
            data={
                **(fuzz_metrics or {}),
                "fuzz_result": str(fuzz_metrics_path) if fuzz_metrics_path.exists() else None,
                "cargo_result": str(fuzz_cargo_path) if fuzz_cargo_path.exists() else None,
                "log": steps["fuzz"]["log"],
            },
        ),
    }

    # M19-9: privacy canaries.
    n2_privacy = n2_tests.get(
        "privacy_canary_sweep_and_web_refusal_in_private_session", {}
    ).get("status")
    acc_privacy = acc_tests.get("privacy_canary_sweep_logs_explain_present_log_and_counters", {}).get("status")
    privacy_logs = []
    if n2_evidence.exists():
        privacy_logs = [
            str(p)
            for p in sorted(n2_evidence.glob("present-privacy-*.jsonl"))
        ]
    m19_9_ok = n2_privacy == "PASS" and acc_privacy == "PASS" and len(privacy_logs) >= 2
    gates["M19-9"] = {
        "title": "Privacy canaries (X-1/X-5/X-6/X-10)",
        **gate_status(
            m19_9_ok,
            reason=None if m19_9_ok else "privacy canary tests failed or present-log evidence missing",
            data={
                "in_process_canary_test": acc_privacy,
                "n2_canary_test": n2_privacy,
                "present_logs": privacy_logs,
                "acceptance_log": steps["acceptance"]["log"],
                "n2_log": str(n2_log),
            },
        ),
    }

    # M19-10: disabled-mode overhead: N2 checks no socket/no connector/safe mode; focus A/B is perf's run.
    disabled_status = n2_tests.get(
        "disabled_connector_creates_no_socket_and_atspi_baseline_is_unchanged", {}
    ).get("status")
    safe_mode_status = n2_tests.get("safe_mode_starts_no_accesskit_listener", {}).get(
        "status"
    )
    m19_10_partial = disabled_status == "PASS" and safe_mode_status == "PASS"
    gates["M19-10"] = {
        "title": "Zero overhead disabled",
        "status": "partial" if m19_10_partial else "fail",
        "reason": (
            "no socket/no connector/AT-SPI baseline (disabled) and safe-mode no listener verified by N2; interleaved release focus-latency A/B (delta p99 <= 0.1 ms) and task/thread process check are not measured here (requires labelled-host perf run)"
            if m19_10_partial
            else "disabled-mode/safe-mode N2 test failed"
        ),
        "measurements": {
            "n2_disabled_test": disabled_status,
            "n2_safe_mode_test": safe_mode_status,
            "no_socket": disabled_status == "PASS",
            "safe_mode_no_socket": safe_mode_status == "PASS",
            "focus_latency_delta_p99_ms": None,
        },
    }

    # M19-11: config schema 9.
    steps["config"] = run_step(
        "config_tests",
        ["cargo", "test"] + prof_args + ["-p", "gorca-config"],
        600,
    )
    cfg_tests, cfg_summary, _ = log_info(steps["config"]["log"])
    m19_11_ok = (
        steps["config"]["exit_code"] == 0
        and cfg_summary is not None
        and cfg_summary["failed"] == 0
        and cfg_summary["passed"] > 0
    )
    gates["M19-11"] = {
        "title": "Config schema 9",
        **gate_status(
            m19_11_ok,
            reason=None if m19_11_ok else "gorca-config tests failed",
            data={
                "summary": cfg_summary,
                "schema_related_tests": {
                    k: v
                    for k, v in cfg_tests.items()
                    if "schema" in k.lower() or "migrat" in k.lower()
                },
                "log": steps["config"]["log"],
            },
        ),
    }

    # M19-12: mapping + text identity.
    steps["sem_accesskit"] = run_step(
        "sem_accesskit",
        ["cargo", "test"] + prof_args + ["-p", "gorca-sem-accesskit"],
        600,
    )
    sem_tests, sem_summary, _ = log_info(steps["sem_accesskit"]["log"])
    m19_12_ok = (
        steps["sem_accesskit"]["exit_code"] == 0
        and sem_summary is not None
        and sem_summary["failed"] == 0
        and sem_summary["passed"] > 0
    )
    gates["M19-12"] = {
        "title": "Mapping + text identity",
        **gate_status(
            m19_12_ok,
            reason=None if m19_12_ok else "gorca-sem-accesskit tests failed",
            data={
                "summary": sem_summary,
                "mapping_and_identity_tests": {
                    k: v
                    for k, v in sem_tests.items()
                    if any(
                        t in k
                        for t in (
                            "mapping",
                            "role",
                            "golden",
                            "text",
                            "identity",
                            "fuse",
                        )
                    )
                },
                "log": steps["sem_accesskit"]["log"],
            },
        ),
    }

    # Overall verdict and evidence conditions.
    statuses = [g["status"] for g in gates.values()]
    if any(s == "fail" for s in statuses):
        overall = "FAIL"
        exit_code = 1
    elif any(s in ("partial", "skip") for s in statuses):
        overall = "PARTIAL"
        exit_code = 2
    else:
        overall = "PASS"
        exit_code = 0

    git_head = None
    git_dirty = None
    try:
        git_head = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        ).stdout.strip() or None
        dirty = subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        ).stdout
        git_dirty = len([l for l in dirty.splitlines() if l.strip()])
    except Exception:
        pass

    result = {
        "schema": 1,
        "kind": "gorca-block050-m19-gates",
        "generated_utc": utc(),
        "started_utc": started_utc,
        "status": overall,
        "quick": quick,
        "profile": profile,
        "conditions": {
            "host": write_result.host_info(),
            "build_profile": profile,
            "quick": quick,
            "storm_secs": 5 if quick else 60,
            "churn_secs": 5 if quick else 60,
            "fuzz_secs": 2 if quick else 10,
            "git_head": git_head,
            "git_dirty_files": git_dirty,
        },
        "gates": gates,
        "steps": steps,
        "manual_checks": {
            "telegram_live": {
                "status": "not_verified_owner_side",
                "reason": "requires authenticated live Telegram Web A; an inline replay fixture cannot prove AT-SPI geometry/action delivery or pointer-helper behavior",
                "prerequisites": [
                    "Private headless GNOME Shell + private a11y bus + mock SSIP speech server + key injection (tests/parity/helper_world.sh pattern)",
                    "Fresh disposable Firefox profile copy with an authenticated Telegram Web A session (no repo credentials; 2FA/session expiry may block; delete the copy after)",
                    "Real gorca daemon with the first-party gorca.telegram-web addon and manifest containing show = \"button\" for the menu action",
                    "Effective config: [plugins] enabled=true synthetic=true; [vactions] enabled=true; [report] virtual_buttons=true synthetic_structure=true",
                    "gorca-helper GNOME Shell extension active for pointer steps",
                ],
                "checklist": [
                    "Quote/reply: activate EmbeddedMessage click/jump-to-original and verify scroll/focus reaches the original message in the same chat; private-quote notification stays client behavior",
                    "Message action: synthetic message-menu button order after host content including inline keyboard/replies; message host primary action does not hijack native controls; context-menu wrapper role/name and MenuItem click/clickAncestor activation",
                    "Header: chat-info click opens the profile right column as a region; header More opens its own menu (Select messages etc.); clarify whether the owner's management menu is the bottom selection toolbar or header More/portal",
                    "Selection mode: entering from message menu/header More, Message Select On/Off state, selection toolbar exposed at the bottom of the message column with working real buttons; Delete/Backspace/Escape/Ctrl+C shortcuts; no fake .message-select-control checkboxes",
                    "Media/mentions/sender links: play/transcribe native press and non-native pointer path resolve a joined target; mention/sender link activation works without wrong-node clicks and never says NoLocation",
                    "URL links still native jump unchanged; audio extents/action probing does not misroute",
                    "X-10/browser refusal still excludes AccessKit web apps and no password/secret text leaks in speech/presentation log/explain",
                ],
            }
        },
    }
    out = RUN_DIR / "gates-result.json"
    out.write_text(json.dumps(result, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    print(f"GATES_RESULT_JSON={out}")
    print(f"STATUS={overall}")
    for gid in sorted(gates):
        g = gates[gid]
        print(f"  {gid}: {g['status']}" + (f" ({g.get('reason')})" if g.get("reason") else ""))
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
