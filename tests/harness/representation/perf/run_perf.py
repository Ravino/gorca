#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Block 0.6.0 representation performance evidence runner (ADR-0036 R-6/R-8).

Runs each ignored test of `gorca-testkit --test representation_perf` in its own release
process, records host conditions honestly (load, governor, pressure, no quiet-host script),
merges conditions so the live desktop wins, and keeps every invocation under
`docs/reports/2026-12-22-perf-engineer-block060-gates/run-.../`.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import secrets
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[4]
BASE_OUT = REPO / "docs/reports/2026-12-22-perf-engineer-block060-gates"
TEST_TARGET = "representation_perf"
PACKAGE = "gorca-testkit"
TEST_SOURCE = REPO / "crates/gorca-testkit/tests/representation_perf.rs"
RUNNER_SOURCE = Path(__file__).resolve()

TESTS = [
    ("r6_latency_budgets", "PERF_R6_BUDGETS", 180),
    ("r6_chooser_command_latency", "PERF_R6_CHOOSER", 180),
    ("r6_hot_path_non_interference", "PERF_R6_HOT_PATH", 240),
    ("r6_reader_occupancy_alerts_stop", "PERF_R6_OCCUPANCY", 180),
    ("r8_feature_store_full_cap_soak", "PERF_R8_STORE", 240),
    ("r8_related_full_cap", "PERF_R8_RELATED_FULL", 240),
    ("r8_related_rebuild_soak", "PERF_R8_RELATED_REBUILD", 240),
]
MIB = 1024.0 * 1024.0


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def run(cmd: list[str], *, env: dict[str, str] | None = None, timeout: int = 30) -> str:
    try:
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, env=env)
        return (p.stdout or "") + (p.stderr or "")
    except Exception as exc:  # pragma: no cover - diagnostics only
        return f"<error {exc}>"


def sourced_env() -> dict[str, str]:
    cmd = [
        "bash",
        "-c",
        'set -e; cd "$1"; . ./env.sh >/dev/null 2>&1; env -0',
        "--",
        str(REPO),
    ]
    p = subprocess.run(cmd, capture_output=True, timeout=60)
    if p.returncode != 0:
        raise RuntimeError(
            "could not source env.sh: " + p.stderr.decode(errors="replace")[-1000:]
        )
    env: dict[str, str] = {}
    for item in p.stdout.split(b"\0"):
        if not item:
            continue
        k, _, v = item.partition(b"=")
        env[k.decode(errors="replace")] = v.decode(errors="replace")
    return env


def cargo_blockers() -> str:
    out = run(["pgrep", "-a", "cargo"]) + run(["pgrep", "-a", "rustc"])
    return out.strip()


def meminfo() -> dict[str, int]:
    vals: dict[str, int] = {}
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            parts = line.split()
            if len(parts) >= 2:
                vals[parts[0].rstrip(":")] = int(parts[1])
    except OSError:
        pass
    return vals


def pressure() -> dict[str, str]:
    out = {}
    for name in ("cpu", "memory", "io"):
        try:
            out[name] = " ".join(
                Path(f"/proc/pressure/{name}").read_text().split()
            )
        except OSError:
            out[name] = "<unavailable>"
    return out


def governors() -> list[str]:
    vals = set()
    for p in sorted(Path("/sys/devices/system/cpu").glob("cpu*/cpufreq/scaling_governor")):
        try:
            vals.add(p.read_text().strip())
        except OSError:
            pass
    return sorted(vals)


def host_conditions() -> dict:
    mi = meminfo()
    load = Path("/proc/loadavg").read_text().split()[:3] if Path("/proc/loadavg").exists() else []
    quiet = REPO / "bench/b1/quiet-host.sh"
    return {
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "logical_cpus": os.cpu_count(),
        "loadavg_1_5_15": load,
        "governors": governors(),
        "mem_total_kib": mi.get("MemTotal"),
        "mem_available_kib": mi.get("MemAvailable"),
        "swap_total_kib": mi.get("SwapTotal"),
        "swap_free_kib": mi.get("SwapFree"),
        "pressure": pressure(),
        "quiet_host_script": str(quiet),
        "quiet_host_present": quiet.exists(),
        "quiet_host_used": False,
        "cargo_concurrency_check": cargo_blockers(),
        "git_head": run(["git", "-C", str(REPO), "rev-parse", "HEAD"]).strip(),
        "git_status_short_count": len(
            [line for line in run(["git", "-C", str(REPO), "status", "--porcelain"]).splitlines() if line]
        ),
    }


def parse_markers(output: str, marker: str) -> dict | None:
    prefix = marker + " "
    for line in output.splitlines():
        if line.startswith(prefix):
            return json.loads(line[len(prefix):])
    # stdout and stderr are merged by capture; handle markers without newline boundaries via substring.
    pos = output.rfind(prefix)
    if pos >= 0:
        chunk = output[pos + len(prefix):]
        try:
            return json.loads(chunk.splitlines()[0])
        except json.JSONDecodeError:
            pass
    return None


def xdg_entries(base: Path) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    for var in ("XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"):
        d = base / var.lower()
        entries = []
        if d.exists():
            for p in sorted(d.rglob("*")):
                entries.append(str(p.relative_to(d)))
        out[var] = entries
    return out


def make_xdg(run_dir: Path, test: str) -> tuple[Path, dict[str, str]]:
    root = run_dir / "xdg_empty" / test
    for var in ("XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"):
        (root / var.lower()).mkdir(parents=True, exist_ok=True)
    return root, {
        var: str(root / var.lower())
        for var in ("XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME")
    }


def check_no_cargo(allow: bool) -> None:
    blockers = cargo_blockers()
    if blockers and not allow:
        print(
            "refusing to run: another cargo/rustc is active (avoid concurrent builds):\n"
            + blockers,
            file=sys.stderr,
        )
        sys.exit(2)


def eval_r6_budgets(m: dict) -> dict:
    limits = {
        "overlay_10k_p99_ms": 1.0,
        "overlay_100k_p99_ms": 10.0,
        "cold_10k_p95_ms": 50.0,
        "cold_100k_p95_ms": 200.0,
        "related_scan_10k_p99_ms": 1.0,
        "related_scan_100k_p99_ms": 10.0,
        "related_warm_query_p99_ms": 30.0,
        "related_cold_2k_p95_ms": 400.0,
        "related_encode_text_p99_us": 50.0,
    }
    checks = {}
    for key, limit in limits.items():
        val = m.get(key)
        checks[key] = {"value": val, "limit": limit, "pass": val is not None and val <= limit}
    return {
        "checks": checks,
        "pass": all(c["pass"] for c in checks.values()),
        "worker_field_10k_ms": m.get("worker_field_10k_ms"),
        "worker_field_100k_ms": m.get("worker_field_100k_ms"),
    }


def eval_r6_chooser(m: dict) -> dict:
    limits = {
        "info_coverage_p99_ms": 5.0,
        "coverage_alternative_p99_ms": 5.0,
        "coverage_list_open_p99_ms": 15.0,
        "cold_chooser_deadline_ms": 255.0,
    }
    checks = {}
    for key, limit in limits.items():
        val = m.get(key)
        checks[key] = {"value": val, "limit": limit, "pass": val is not None and val <= limit}
    return {"checks": checks, "pass": all(c["pass"] for c in checks.values())}


def eval_r6_hot_path(m: dict) -> dict:
    base = m.get("baseline_key_to_speech_p99_ms")
    loaded = m.get("loaded_key_to_speech_p99_ms")
    delta = m.get("abs_delta_p99_ms")
    alerts = m.get("alerts_and_stop") or {}
    stop = m.get("stop") or {}
    checks = {
        "baseline_p99_under_15ms": {"value": base, "limit": 15.0, "pass": base is not None and base < 15.0},
        "loaded_p99_under_15ms": {"value": loaded, "limit": 15.0, "pass": loaded is not None and loaded < 15.0},
        "abs_delta_p99_under_ceiling_0.5ms": {"value": delta, "limit": 0.5, "pass": delta is not None and delta <= 0.5},
        "abs_delta_p99_target_0.2ms": {"value": delta, "limit": 0.2, "pass": delta is not None and delta <= 0.2},
        "background_build_active": {"value": m.get("background_build_active"), "pass": bool(m.get("background_build_active"))},
        "announcement_alert_speaks": {
            "value": alerts.get("text"),
            "pass": isinstance(alerts.get("text"), str) and "PERF ALERT" in alerts.get("text", ""),
        },
        "input_alert_speaks": {
            "value": alerts.get("input_alert_text"),
            "pass": isinstance(alerts.get("input_alert_text"), str) and len(alerts.get("input_alert_text", "")) > 0,
        },
        "stop_has_no_speech": {"value": stop.get("no_speech_after_stop"), "pass": stop.get("no_speech_after_stop") is True},
        "stop_notifies_epoch": {"value": stop.get("epoch_notify_present"), "pass": stop.get("epoch_notify_present") is True},
        "post_stop_key_speaks": {"value": stop.get("post_stop_key_speaks"), "pass": stop.get("post_stop_key_speaks") is True},
    }
    ceiling = all(
        checks[k]["pass"]
        for k in (
            "baseline_p99_under_15ms",
            "loaded_p99_under_15ms",
            "abs_delta_p99_under_ceiling_0.5ms",
            "background_build_active",
            "announcement_alert_speaks",
            "input_alert_speaks",
            "stop_has_no_speech",
            "stop_notifies_epoch",
            "post_stop_key_speaks",
        )
    )
    return {
        "checks": checks,
        "pass": ceiling,
        "target_met_0.2ms": bool(checks["abs_delta_p99_target_0.2ms"]["pass"]),
        "delta_p99_ms": m.get("delta_p99_ms"),
        "loaded_minus_baseline_p99_ms": m.get("delta_p99_ms"),
    }


def eval_r6_occupancy(m: dict) -> dict:
    base = (m.get("baseline") or {}).get("key", {}).get("summary_us", {})
    loaded = (m.get("loaded") or {}).get("key", {}).get("summary_us", {})
    b99 = base.get("p99_us")
    l99 = loaded.get("p99_us")
    delta = None if b99 is None or l99 is None else l99 - b99
    bl = (m.get("baseline") or {})
    ld = (m.get("loaded") or {})
    n = (m.get("baseline") or {}).get("n", 0)
    checks = {
        "baseline_reader_p99_under_100us": {"value": b99, "limit": 100.0, "pass": b99 is not None and b99 < 100.0},
        "loaded_reader_p99_under_100us": {"value": l99, "limit": 100.0, "pass": l99 is not None and l99 < 100.0},
        "reader_p99_delta_us": {
            "value": delta,
            "limit": 50.0,
            "pass": delta is not None and delta <= 50.0,
            "note": "ADR R-6 says Reader occupancy unchanged with no separate number; M-14 budget is 100 us. The bound records the absolute p99 shift; loaded must also stay under 100 us.",
        },
        "background_build_active": {"value": m.get("background_build_active"), "pass": bool(m.get("background_build_active"))},
        "input_alert_speaks_all": {
            "value": {"baseline": bl.get("input_alert", {}).get("speaks"), "loaded": ld.get("input_alert", {}).get("speaks")},
            "pass": bl.get("input_alert", {}).get("speaks") == n and ld.get("input_alert", {}).get("speaks") == n,
        },
        "stop_silent_all": {
            "value": {"baseline": bl.get("stop", {}).get("silent"), "loaded": ld.get("stop", {}).get("silent")},
            "pass": bl.get("stop", {}).get("silent") == n and ld.get("stop", {}).get("silent") == n,
        },
        "announcement_speaks_info": {
            "value": {"baseline": bl.get("announcement", {}).get("speaks"), "loaded": ld.get("announcement", {}).get("speaks")},
            "pass": True,
            "note": "direct Reader fair-queue notice throttles without speech-completion feedback; Core announcement is checked in r6_hot_path_non_interference",
        },
    }
    return {"checks": checks, "pass": all(c["pass"] for c in checks.values())}


def eval_r8_store(m: dict) -> dict:
    budget = m.get("default_store_budget_bytes", 96 * 1024 * 1024)
    cycles = m.get("cycles") or []
    first = cycles[0] if cycles else {}
    lru = m.get("lru_soak") or {}
    privacy = m.get("privacy") or {}
    checks = {
        "store_bytes_within_96mib": {"value": first.get("bytes"), "limit": budget, "pass": first.get("bytes") is not None and first.get("bytes") <= budget},
        "store_cap_hit_partial": {"value": first.get("partial"), "pass": first.get("partial") is True},
        "deterministic_cap_3_cycles": {"value": m.get("deterministic_cap"), "pass": m.get("deterministic_cap") is True},
        "lru_bytes_bounded": {"value": lru.get("max_bytes"), "limit": budget, "pass": lru.get("max_bytes") is not None and lru.get("max_bytes") <= budget},
        "lru_evictions_positive": {"value": lru.get("evictions"), "pass": (lru.get("evictions") or 0) > 0},
        "lru_not_partial": {"value": lru.get("partial"), "pass": lru.get("partial") is False},
        "soak_growth_last_cycle_bounded": {"value": m.get("soak_growth_last_cycle_mib"), "limit": 8.0, "pass": m.get("soak_growth_last_cycle_mib") is not None and m.get("soak_growth_last_cycle_mib") <= 8.0},
        "no_new_fds": {"value": privacy.get("new_fds"), "pass": privacy.get("new_fds") == []},
        "no_xdg_files": {"value": {"before": privacy.get("xdg_before_entries"), "after": privacy.get("xdg_after_entries")}, "pass": privacy.get("xdg_before_entries") == privacy.get("xdg_after_entries")},
        "debug_redacted": {"value": privacy.get("debug_has_canary"), "pass": privacy.get("debug_has_canary") is False},
        "flag_off_zero": {
            "value": m.get("flag_off"),
            "pass": (m.get("flag_off") or {}).get("enabled") is False
            and (m.get("flag_off") or {}).get("counters_zero") is True,
        },
    }
    return {"checks": checks, "pass": all(c["pass"] for c in checks.values())}


def eval_r8_related_full(m: dict) -> dict:
    privacy = m.get("privacy") or {}
    full = m.get("full_index") or {}
    checks = {
        "full_store_within_96mib": {"value": full.get("store_bytes"), "limit": 96 * 1024 * 1024, "pass": full.get("store_within_96mib") is True},
        "full_accounted_within_96mib": {"value": full.get("accounted_bytes"), "limit": 96 * 1024 * 1024, "pass": full.get("accounted_within_96mib") is True},
        "full_cached_ready": {"value": m.get("full_cached_ready"), "pass": m.get("full_cached_ready") is True},
        "canary_redacted": {"value": privacy.get("canary_absent_from_debug_and_counters"), "pass": privacy.get("canary_absent_from_debug_and_counters") is True},
        "no_new_fds": {"value": privacy.get("new_fds"), "pass": privacy.get("new_fds") == []},
        "no_xdg_files": {"value": {"before": privacy.get("xdg_before_entries"), "after": privacy.get("xdg_after_entries")}, "pass": privacy.get("xdg_before_entries") == privacy.get("xdg_after_entries")},
    }
    limitations = {
        "full_index_partial": full.get("partial"),
        "full_store_cap_reached": bool(full.get("store_bytes", 0) >= 96 * 1024 * 1024 - 1024 * 1024),
        "default_max_nodes": m.get("default_max_nodes"),
        "vector_entries": full.get("vector_entries"),
        "note": "A production Document snapshot is capped by DEFAULT_MAX_NODES=50,000; a related index therefore cannot fill the 96 MiB FeatureStore budget through the live source path. The direct FeatureStore test fills the full 96 MiB.",
    }
    return {"checks": checks, "pass": all(c["pass"] for c in checks.values()), "limitations": limitations}


def eval_r8_related_rebuild(m: dict) -> dict:
    privacy = m.get("privacy") or {}
    ra = m.get("rebuild_a_index") or {}
    rb = m.get("rebuild_b_index") or {}
    rc = m.get("rebuild_c_index") or {}
    checks = {
        "rebuild_a_within_96mib": {"value": ra.get("accounted_bytes"), "pass": ra.get("accounted_within_96mib") is True},
        "rebuild_b_within_96mib": {"value": rb.get("accounted_bytes"), "pass": rb.get("accounted_within_96mib") is True},
        "rebuild_c_within_96mib": {"value": rc.get("accounted_bytes"), "pass": rc.get("accounted_within_96mib") is True},
        "rebuild_a_cached_ready": {"value": m.get("rebuild_a_cached_ready"), "pass": m.get("rebuild_a_cached_ready") is True},
        "rebuild_b_cached_ready": {"value": m.get("rebuild_b_cached_ready"), "pass": m.get("rebuild_b_cached_ready") is True},
        "rebuild_c_cached_ready": {"value": m.get("rebuild_c_cached_ready"), "pass": m.get("rebuild_c_cached_ready") is True},
        "warm_index_evicted_before_rebuild": {
            "value": m.get("warm_a_after_b_request"),
            "pass": m.get("warm_a_after_b_request") == "Missing",
        },
        "rebuild_hwm_delta_bounded": {"value": m.get("rebuild_hwm_delta_mib"), "limit": 8.0, "pass": m.get("rebuild_hwm_delta_mib") is not None and m.get("rebuild_hwm_delta_mib") <= 8.0},
        "rebuild_rss_delta_bounded": {"value": m.get("rebuild_rss_delta_mib"), "limit": 8.0, "pass": m.get("rebuild_rss_delta_mib") is not None and m.get("rebuild_rss_delta_mib") <= 8.0},
        "soak_hwm_delta_bounded": {"value": m.get("soak_hwm_delta_mib"), "limit": 8.0, "pass": m.get("soak_hwm_delta_mib") is not None and m.get("soak_hwm_delta_mib") <= 8.0},
        "soak_rss_delta_bounded": {"value": m.get("soak_rss_delta_mib"), "limit": 8.0, "pass": m.get("soak_rss_delta_mib") is not None and m.get("soak_rss_delta_mib") <= 8.0},
        "canary_redacted": {"value": privacy.get("canary_absent_from_debug_and_counters"), "pass": privacy.get("canary_absent_from_debug_and_counters") is True},
        "no_new_fds": {"value": privacy.get("new_fds"), "pass": privacy.get("new_fds") == []},
        "no_xdg_files": {"value": {"before": privacy.get("xdg_before_entries"), "after": privacy.get("xdg_after_entries")}, "pass": privacy.get("xdg_before_entries") == privacy.get("xdg_after_entries")},
    }
    return {"checks": checks, "pass": all(c["pass"] for c in checks.values())}


EVALUATORS = {
    "r6_latency_budgets": eval_r6_budgets,
    "r6_chooser_command_latency": eval_r6_chooser,
    "r6_hot_path_non_interference": eval_r6_hot_path,
    "r6_reader_occupancy_alerts_stop": eval_r6_occupancy,
    "r8_feature_store_full_cap_soak": eval_r8_store,
    "r8_related_full_cap": eval_r8_related_full,
    "r8_related_rebuild_soak": eval_r8_related_rebuild,
}


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--allow-concurrent", action="store_true", help="do not refuse when pgrep sees cargo/rustc")
    ap.add_argument("--only", nargs="*", help="test names to run (default: all)")
    ap.add_argument("--output-root", default=str(BASE_OUT))
    args = ap.parse_args()
    selected = [(n, m, t) for (n, m, t) in TESTS if not args.only or n in args.only]
    if not selected:
        print("no matching tests", file=sys.stderr)
        return 2

    check_no_cargo(args.allow_concurrent)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    run_dir = Path(args.output_root) / f"run-{stamp}-{secrets.token_hex(3)}"
    run_dir.mkdir(parents=True, exist_ok=False)
    print(f"artifacts: {run_dir}", flush=True)

    env = sourced_env()
    conditions = {
        "start": host_conditions(),
        "harness": {
            "test_source": str(TEST_SOURCE.relative_to(REPO)),
            "test_source_sha256": sha256(TEST_SOURCE),
            "runner": str(RUNNER_SOURCE.relative_to(REPO)),
            "runner_sha256": sha256(RUNNER_SOURCE),
            "profile": "release",
            "test_command": [
                "cargo", "test", "--release", "-p", PACKAGE, "--test", TEST_TARGET,
                "--", "--ignored", "--exact", "--nocapture", "--test-threads=1", "<test>",
            ],
            "note": "in-process tests only; no live desktop/bus/session interaction; each test in its own process",
        },
    }

    # Build test target first so per-test timing excludes compilation.
    cargo = shutil.which("cargo", path=env.get("PATH")) or "cargo"
    build_cmd = [
        cargo, "test", "--release", "-p", PACKAGE, "--test", TEST_TARGET, "--no-run",
    ]
    t0 = time.monotonic()
    build = subprocess.run(
        build_cmd, cwd=REPO, env=env, capture_output=True, text=True, timeout=900
    )
    (run_dir / "build.log").write_text(build.stdout + build.stderr)
    conditions["build"] = {
        "command": build_cmd,
        "returncode": build.returncode,
        "elapsed_s": round(time.monotonic() - t0, 3),
    }
    if build.returncode != 0:
        (run_dir / "results.json").write_text(json.dumps({"conditions": conditions, "build_failed": True}, indent=2))
        print(f"build failed; see {run_dir / 'build.log'}", file=sys.stderr)
        return 1

    results = {
        "schema": "gorca.representation.perf.v1",
        "run_dir": str(run_dir.relative_to(REPO)),
        "conditions": conditions,
        "tests": {},
    }

    for name, marker, timeout in selected:
        check_no_cargo(args.allow_concurrent)
        before = host_conditions()
        xdg_root, xdg_env = make_xdg(run_dir, name)
        test_env = dict(env)
        test_env.update(xdg_env)
        cmd = [
            cargo, "test", "--release", "-p", PACKAGE, "--test", TEST_TARGET,
            "--", "--ignored", "--exact", "--nocapture", "--test-threads=1", name,
        ]
        t0 = time.monotonic()
        timed_out = False
        try:
            p = subprocess.run(
                cmd, cwd=REPO, env=test_env, capture_output=True, text=True, timeout=timeout
            )
            out = p.stdout + p.stderr
            rc = p.returncode
        except subprocess.TimeoutExpired as exc:
            timed_out = True
            out = (exc.stdout or "") + (exc.stderr or "")
            if isinstance(out, bytes):
                out = out.decode(errors="replace")
            rc = -9
        elapsed = time.monotonic() - t0
        (run_dir / f"{name}.log").write_text(out)
        parcel = parse_markers(out, marker)
        after = host_conditions()
        xdg_after = xdg_entries(xdg_root)
        xdg_before = {var: [] for var in xdg_after}
        test_result = {
            "command": cmd,
            "marker": marker,
            "returncode": rc,
            "timed_out": timed_out,
            "elapsed_s": round(elapsed, 3),
            "host_before": before,
            "host_after": after,
            "xdg_before": xdg_before,
            "xdg_after": xdg_after,
            "marker_found": parcel is not None,
            "data": parcel,
        }
        if parcel is not None:
            test_result["evaluation"] = EVALUATORS[name](parcel)
        else:
            test_result["evaluation"] = {"pass": False, "error": "marker missing"}
        test_result["ok"] = bool(rc == 0 and parcel is not None and test_result["evaluation"].get("pass"))
        results["tests"][name] = test_result
        data = parcel or {}
        ev = test_result["evaluation"]
        print(
            f"{name}: rc={rc} ok={test_result['ok']} pass={ev.get('pass')} "
            f"elapsed={elapsed:.2f}s",
            flush=True,
        )
        # Print key headline values without dumping the raw sample arrays.
        for k in (
            "overlay_10k_p99_ms", "overlay_100k_p99_ms", "cold_10k_p95_ms",
            "cold_100k_p95_ms", "related_cold_2k_p95_ms", "related_warm_query_p99_ms",
            "related_scan_10k_p99_ms", "related_scan_100k_p99_ms",
            "related_encode_text_p99_us", "baseline_key_to_speech_p99_ms",
            "loaded_key_to_speech_p99_ms", "abs_delta_p99_ms",
            "info_coverage_p99_ms", "coverage_list_open_p99_ms",
            "cold_chooser_deadline_ms", "bytes", "inserted", "rejected",
            "rss_delta_after_cycles_mib", "hwm_delta_peak_mib",
            "full_build_ms", "full_rss_delta_mib", "full_hwm_delta_mib",
            "rebuild_hwm_delta_mib", "rebuild_rss_delta_mib",
        ):
            if k in data:
                print(f"    {k}={data[k]}", flush=True)

    conditions["end"] = host_conditions()
    results["gates"] = {
        "r6_budgets_pass": results["tests"].get("r6_latency_budgets", {}).get("evaluation", {}).get("pass"),
        "r6_chooser_pass": results["tests"].get("r6_chooser_command_latency", {}).get("evaluation", {}).get("pass"),
        "r6_hot_path_pass": results["tests"].get("r6_hot_path_non_interference", {}).get("evaluation", {}).get("pass"),
        "r6_hot_path_target_0.2ms": results["tests"].get("r6_hot_path_non_interference", {}).get("evaluation", {}).get("target_met_0.2ms"),
        "r6_reader_occupancy_pass": results["tests"].get("r6_reader_occupancy_alerts_stop", {}).get("evaluation", {}).get("pass"),
        "r8_store_pass": results["tests"].get("r8_feature_store_full_cap_soak", {}).get("evaluation", {}).get("pass"),
        "r8_related_full_pass": results["tests"].get("r8_related_full_cap", {}).get("evaluation", {}).get("pass"),
        "r8_related_rebuild_pass": results["tests"].get("r8_related_rebuild_soak", {}).get("evaluation", {}).get("pass"),
        "r8_related_limitations": results["tests"].get("r8_related_full_cap", {}).get("evaluation", {}).get("limitations"),
    }
    results["all_ok"] = all(t.get("ok") for t in results["tests"].values()) and len(results["tests"]) == len(selected)
    (run_dir / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    (run_dir / "conditions.json").write_text(json.dumps(conditions, indent=2) + "\n")
    print(f"wrote {run_dir / 'results.json'}")
    return 0 if results["all_ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
