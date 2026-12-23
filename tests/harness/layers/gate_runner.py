#!/usr/bin/env python3
"""Block 0.8.0 layered-contract / compute / experience / map / weights evidence runner.

Runs the 0.7.0 content gate runner (updated to schema 12) as the content/golden/N2 leg and
adds the 0.8.0 gates from ADR-0038 and ADR-0039: layer contracts/DAG/truth, CPU kernels and
disable profiles, experience heuristics, SOM map, weights pack/quality, schema 12, privacy
canaries, X-5/X-6/X-10, counters/layer health. Every run directory is unique; results are
never overwritten. All commands are release-mode private/workspace tests and CLI checks
without touching the live session.
"""
import argparse
import datetime
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "content"))
import write_result  # noqa: E402

ROOT = HERE.parents[2]
FIXTURE = ROOT / "crates/gorca-testkit/fixtures/gorca_weights_v1.gwgt"
WEIGHTS_REPORT = ROOT / "tools/research/weights/eval_report.json"
TRAIN_SCRIPT = ROOT / "tools/research/weights/train_weights.py"
WEIGHTS_SHA = "d3ef28f4729e372a4dcacc5933df27f85e39e0e832c8873202638c6a6fbaf64a"
WEIGHTS_BYTES = 944864
CONTENT_RUNNER = ROOT / "tests/harness/content/gate_runner.py"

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
]


def utc():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def cargo_args(profile):
    return ["--release"] if profile == "release" else []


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
    print(f"[layer-gates] {name}: exit={exit_code} elapsed={elapsed:.2f}s log={log_path}")
    return {
        "name": name,
        "cmd": cmd,
        "exit_code": exit_code,
        "timeout": timed_out,
        "elapsed_s": round(elapsed, 3),
        "log": str(log_path),
    }


def log_info(log):
    return write_result.parse_log(str(log))


def find_markers(log, prefix):
    try:
        text = Path(log).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    out = []
    for line in text.splitlines():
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


def gate(status, reason=None, data=None):
    out = {"status": status}
    if reason:
        out["reason"] = reason
    if data is not None:
        out["measurements"] = data
    return out


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def test_status(tests, name=None, contains=None):
    if contains is None:
        return tests.get(name)
    matches = [v for k, v in tests.items() if contains in k]
    if not matches:
        return None
    if all(m.get("status") == "PASS" for m in matches):
        return {"status": "PASS", "matched": [k for k in tests if contains in k]}
    return {"status": "FAIL", "matched": [k for k in tests if contains in k]}


def all_tests_pass(tests, needles):
    out = {}
    ok = True
    for needle in needles:
        if "::" in needle or needle.endswith("_") or needle.startswith("x5_") or needle.startswith("x6_"):
            st = test_status(tests, contains=needle)
        else:
            st = test_status(tests, contains=needle)
        out[needle] = st
        if not st or st.get("status") != "PASS":
            ok = False
    return ok, out


def suite_ok(step, summary, min_passed=1):
    return (
        step is not None
        and step["exit_code"] == 0
        and summary is not None
        and summary.get("failed") == 0
        and summary.get("passed", 0) >= min_passed
    )


def text_of(step):
    try:
        return Path(step["log"]).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def run_gorca(name, args, timeout=60, env_extra=None):
    return run_step(name, [str(GORCA_BIN)] + args, timeout, env_extra=env_extra)


def criterion_times(log):
    try:
        lines = Path(log).read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return {}
    out = {}
    for i, line in enumerate(lines):
        if "time:" not in line:
            continue
        m = re.search(r"time:\s+\[([^\]]+)\]", line)
        if not m:
            continue
        bid = line[: line.find("time:")].strip()
        if not bid and i > 0:
            bid = lines[i - 1].strip()
        if bid and bid not in ("change:", "thrpt:") and not bid.startswith("change"):
            out[bid] = m.group(1).strip()
    return out


def main():
    global RUN_DIR, GORCA_BIN
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--profile", choices=["debug", "release"], default="release")
    ap.add_argument("--quick", action="store_true", help="skip the 10^5 fuzz and training repro")
    ap.add_argument("--skip-content-runner", action="store_true")
    ap.add_argument("--content-result", default=None)
    ap.add_argument("--skip-xtask", action="store_true")
    ap.add_argument("--skip-training", action="store_true")
    ap.add_argument("--skip-benches", action="store_true")
    args = ap.parse_args()
    RUN_DIR = Path(args.run_dir).resolve()
    RUN_DIR.mkdir(parents=True, exist_ok=True)
    profile = args.profile
    prof = cargo_args(profile)
    GORCA_BIN = ROOT / "target" / profile / "gorca"
    started_utc = utc()
    steps = {}
    gates = {}

    # ---------------------------------------------------------------- nested content runner
    nested = None
    nested_path = None
    if args.content_result:
        nested_path = Path(args.content_result).resolve()
    elif not args.skip_content_runner:
        content_dir = RUN_DIR / "content-gates"
        content_dir.mkdir(parents=True, exist_ok=True)
        cmd = [sys.executable, str(CONTENT_RUNNER), "--run-dir", str(content_dir), "--profile", profile]
        if args.quick:
            cmd.append("--quick")
        if args.skip_xtask:
            cmd.append("--skip-xtask")
        steps["content_runner"] = run_step("content_runner", cmd, 2400)
        nested_path = content_dir / "gates-result.json"
    if nested_path is not None and nested_path.exists():
        try:
            nested = json.loads(nested_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            nested = None

    # Binary: built by the content runner; otherwise build here.
    if not (GORCA_BIN.exists() and steps.get("content_runner", {}).get("exit_code") == 0):
        steps["build_gorca"] = run_step(
            "build_gorca",
            ["cargo", "build"] + prof + ["-p", "gorca-daemon", "--bin", "gorca"],
            1800,
        )
    bin_ok = GORCA_BIN.exists()

    # ---------------------------------------------------------------- new pure crates
    steps["layer_tests"] = run_step(
        "layer_tests", ["cargo", "test"] + prof + ["-p", "gorca-layer"], 900
    )
    layer_tests, layer_summary, _ = log_info(steps["layer_tests"]["log"])
    steps["map_tests"] = run_step(
        "map_tests", ["cargo", "test"] + prof + ["-p", "gorca-map"], 900
    )
    map_tests, map_summary, _ = log_info(steps["map_tests"]["log"])
    steps["exp_tests"] = run_step(
        "exp_tests", ["cargo", "test"] + prof + ["-p", "gorca-exp"], 900
    )
    exp_tests, exp_summary, _ = log_info(steps["exp_tests"]["log"])

    # ---------------------------------------------------------------- CPU kernels / profiles
    steps["cpu_tests"] = run_step(
        "cpu_tests", ["cargo", "test"] + prof + ["-p", "gorca-cpu"], 900
    )
    cpu_tests, cpu_summary, _ = log_info(steps["cpu_tests"]["log"])
    profiles = {}
    for pname in ["all", "avx2", "avx2,fma", "avx2,fma,sse4.1"]:
        slug = pname.replace(",", "_").replace(".", "")
        st = run_step(
            f"cpu_profile_{slug}",
            ["cargo", "test"] + prof + ["-p", "gorca-cpu", "--test", "f32_api", "--", "--nocapture"],
            900,
            env_extra={"GORCA_CPU_DISABLE": pname},
        )
        tests, summary, _ = log_info(st["log"])
        profiles[pname] = {"step": st, "tests": tests, "summary": summary}
    steps["vector_tests"] = run_step(
        "vector_tests", ["cargo", "test"] + prof + ["-p", "gorca-vector"], 900
    )
    vector_tests, vector_summary, _ = log_info(steps["vector_tests"]["log"])
    steps["vector_tests_all"] = run_step(
        "vector_tests_all",
        ["cargo", "test"] + prof + ["-p", "gorca-vector"],
        900,
        env_extra={"GORCA_CPU_DISABLE": "all"},
    )
    vector_all_tests, vector_all_summary, _ = log_info(steps["vector_tests_all"]["log"])
    steps["content_tests_all"] = run_step(
        "content_tests_all",
        ["cargo", "test"] + prof + ["-p", "gorca-content"],
        1200,
        env_extra={"GORCA_CPU_DISABLE": "all"},
    )
    content_all_tests, content_all_summary, _ = log_info(steps["content_tests_all"]["log"])

    fuzz = {}
    if not args.quick:
        for name, pkg, kind, test, marker in [
            ("fuzz_vector_host", "gorca-vector", "lib", "tests::screening_fuzz_100k_cases_match_canonical", None),
            ("fuzz_vector_all", "gorca-vector", "lib", "tests::screening_fuzz_100k_cases_match_canonical", None),
            ("fuzz_content_host", "gorca-content", "lib", "tests::fused_scan_screening_fuzz_100k_cases_match_canonical", None),
            ("fuzz_content_all", "gorca-content", "lib", "tests::fused_scan_screening_fuzz_100k_cases_match_canonical", None),
        ]:
            env_extra = {"GORCA_CPU_DISABLE": "all"} if name.endswith("_all") else None
            st = run_step(
                name,
                ["cargo", "test"] + prof + ["-p", pkg, f"--{kind}", test, "--", "--ignored", "--exact", "--nocapture"],
                900,
                env_extra=env_extra,
            )
            tests, summary, _ = log_info(st["log"])
            fuzz[name] = {"step": st, "tests": tests, "summary": summary}
    else:
        fuzz = {"skipped": True}

    # ---------------------------------------------------------------- testkit gates
    steps["layer_gates"] = run_step(
        "layer_gates",
        ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "layer_gates",
         "--", "--nocapture", "--test-threads=1"],
        900,
    )
    layer_gate_tests, layer_gate_summary, _ = log_info(steps["layer_gates"]["log"])
    map_markers = find_markers(steps["layer_gates"]["log"], "GATE_LAYER_MAP ")
    privacy_markers = find_markers(steps["layer_gates"]["log"], "GATE_LAYER_PRIVACY ")
    map_marker = map_markers[-1] if map_markers else None
    privacy_marker = privacy_markers[-1] if privacy_markers else None

    steps["weights_gates"] = run_step(
        "weights_gates",
        ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "weights_gates",
         "--", "--nocapture", "--test-threads=1"],
        900,
    )
    weights_tests, weights_summary, _ = log_info(steps["weights_gates"]["log"])
    w1_markers = find_markers(steps["weights_gates"]["log"], "GATE_W1 ")
    w1 = w1_markers[-1] if w1_markers else None

    # ---------------------------------------------------------------- core experience/map/command tests
    steps["core_experience"] = run_step(
        "core_experience",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "experience"],
        1200,
    )
    core_exp_tests, core_exp_summary, _ = log_info(steps["core_experience"]["log"])
    steps["core_map"] = run_step(
        "core_map",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "map::"],
        1200,
    )
    core_map_tests, core_map_summary, _ = log_info(steps["core_map"]["log"])

    # Nested content logs for tests run there.
    nested_steps = (nested or {}).get("steps") or {}
    nested_tests = {}
    nested_summaries = {}
    for key in ["content_tests", "represent_tests", "config_tests", "core_representation",
                "core_secret_x5_x6", "testkit_content_gates", "core_preview", "core_bind_spec",
                "daemon_control_tests", "daemon_content_export", "features_tests",
                "related_quality", "content_n2"]:
        st = nested_steps.get(key)
        if isinstance(st, dict) and st.get("log") and Path(st["log"]).exists():
            t, s, _ = log_info(st["log"])
            nested_tests[key] = t
            nested_summaries[key] = s
    content_tests = nested_tests.get("content_tests", {})
    content_summary = nested_summaries.get("content_tests")
    represent_tests = nested_tests.get("represent_tests", {})
    represent_summary = nested_summaries.get("represent_tests")
    config_tests = nested_tests.get("config_tests", {})
    config_summary = nested_summaries.get("config_tests")
    core_repr_tests = nested_tests.get("core_representation", {})
    core_repr_summary = nested_summaries.get("core_representation")
    secret_tests = nested_tests.get("core_secret_x5_x6", {})
    secret_summary = nested_summaries.get("core_secret_x5_x6")
    tk_tests = nested_tests.get("testkit_content_gates", {})
    tk_summary = nested_summaries.get("testkit_content_gates")
    content_n2_tests = nested_tests.get("content_n2", {})

    # ---------------------------------------------------------------- daemon weights tests
    steps["daemon_weights_tests"] = run_step(
        "daemon_weights_tests",
        ["cargo", "test"] + prof + ["-p", "gorca-daemon", "--lib", "weights"],
        900,
    )
    daemon_weights_tests, daemon_weights_summary, _ = log_info(steps["daemon_weights_tests"]["log"])

    # ---------------------------------------------------------------- xtask (fallback if nested skipped)
    if args.skip_xtask:
        xtask_gates = {"skipped": True}
        xtask_ok = False
    elif nested and isinstance(nested.get("gates", {}).get("CB-8", {}).get("measurements", {}).get("xtask"), dict):
        xtask_gates = nested["gates"]["CB-8"]["measurements"]["xtask"]
        xtask_ok = all(xtask_gates.get(n, {}).get("exit_code") == 0 for n in ("deps", "strings", "legacy"))
    else:
        xtask_gates = {}
        for name, sub in (("deps", "deps"), ("strings", "strings"), ("legacy", "legacy")):
            xtask_gates[name] = run_step(
                f"xtask_{name}", ["cargo", "run"] + prof + ["-p", "xtask", "--", sub], 900
            )
        xtask_ok = all(xtask_gates[n]["exit_code"] == 0 for n in ("deps", "strings", "legacy"))

    # ---------------------------------------------------------------- CLI evidence
    cli = {"weights": {}, "config": {}}
    if bin_ok:
        cli["weights"]["verify_text"] = run_gorca(
            "weights_verify_text", ["weights", "verify", str(FIXTURE)], timeout=30
        )
        cli["weights"]["verify_json"] = run_gorca(
            "weights_verify_json", ["weights", "verify", str(FIXTURE), "--json"], timeout=30
        )
        bad_dir = RUN_DIR / "weights-cli"
        bad_dir.mkdir(exist_ok=True)
        tampered = bad_dir / "tampered.gwgt"
        raw = bytearray(FIXTURE.read_bytes())
        raw[-1] ^= 0xFF
        tampered.write_bytes(raw)
        invalid = bad_dir / "invalid.gwgt"
        invalid.write_bytes(b"not a pack")
        cli["weights"]["tampered"] = run_gorca(
            "weights_verify_tampered", ["weights", "verify", str(tampered)], timeout=30
        )
        cli["weights"]["invalid"] = run_gorca(
            "weights_verify_invalid", ["weights", "verify", str(invalid)], timeout=30
        )
        cli["weights"]["missing"] = run_gorca(
            "weights_verify_missing", ["weights", "verify", str(bad_dir / "missing.gwgt")], timeout=30
        )
        json_text = text_of(cli["weights"]["verify_json"]).strip()
        try:
            verify_json = json.loads(json_text)
        except json.JSONDecodeError:
            verify_json = None
        cli["weights"]["parsed_json"] = verify_json

        cfgdir = RUN_DIR / "config-cli"
        cfgdir.mkdir(exist_ok=True)
        warn_cfg = cfgdir / "layer-warnings.toml"
        warn_cfg.write_text(
            "schema = 12\n[experimental]\nmap_surface = true\nexperience_heuristics = true\n"
            "experience_model = true\nexperience_map = true\nlearned_weights = true\n",
            encoding="utf-8",
        )
        clean_cfg = cfgdir / "clean.toml"
        clean_cfg.write_text("schema = 12\n", encoding="utf-8")
        cli["config"]["warnings"] = run_gorca(
            "config_check_layer_warnings", ["config", "check", str(warn_cfg)], timeout=30
        )
        cli["config"]["clean"] = run_gorca(
            "config_check_clean", ["config", "check", str(clean_cfg)], timeout=30
        )
        wout = text_of(cli["config"]["warnings"])
        cli["config"]["warning_checks"] = {
            "map_surface_needs_representation": "experimental.map_surface has no effect without experimental.representation" in wout,
            "experience_heuristics_needs_experience": "experimental.experience_heuristics has no effect without experimental.experience" in wout,
            "experience_model_needs_experience": "experimental.experience_model has no effect without experimental.experience" in wout,
            "experience_map_needs_experience": "experimental.experience_map has no effect without experimental.experience" in wout,
            "learned_weights_needs_semantic_graph": "experimental.learned_weights has no effect without experimental.semantic_graph" in wout,
            "learned_weights_needs_representation": "experimental.learned_weights has no effect without experimental.representation" in wout,
            "learned_weights_unverifiable_by_config": "experimental.learned_weights cannot be verified by config check" in wout,
        }
        cli["config"]["warnings_exit"] = cli["config"]["warnings"]["exit_code"]
        cli["config"]["clean_exit"] = cli["config"]["clean"]["exit_code"]

    # ---------------------------------------------------------------- training reproducibility
    repro = {"skipped": True}
    if not args.quick and not args.skip_training:
        repro_dir = RUN_DIR / "weights-repro"
        repro_dir.mkdir(exist_ok=True)
        out_pack = repro_dir / "gorca_weights_v1.gwgt"
        out_report = repro_dir / "eval_report.json"
        st = run_step(
            "train_weights_repro",
            [sys.executable, str(TRAIN_SCRIPT), "--out-pack", str(out_pack), "--out-report", str(out_report)],
            900,
        )
        repro = {"step": st, "skipped": False}
        if st["exit_code"] == 0 and out_pack.exists():
            repro["sha256"] = sha256_file(out_pack)
            repro["bytes"] = out_pack.stat().st_size
            repro["byte_identical"] = out_pack.read_bytes() == FIXTURE.read_bytes()
            repro["sha_matches_fixture"] = repro["sha256"] == WEIGHTS_SHA
            try:
                rr = json.loads(out_report.read_text(encoding="utf-8"))
                repro["report_pack_sha256"] = rr.get("pack_sha256")
                repro["report_bytes"] = rr.get("pack_bytes")
            except (OSError, json.JSONDecodeError):
                pass
        else:
            repro["byte_identical"] = False
            repro["sha_matches_fixture"] = False

    # ---------------------------------------------------------------- bench evidence
    benches = {"skipped": args.skip_benches}
    if not args.skip_benches:
        bench_env = None
        for name, pkg, bench, filt in [
            ("bench_cpu", "gorca-cpu", "kernels", "f32-dot-fast|f32-matvec|f32-topk|f32-l2sq"),
            ("bench_vector_host", "gorca-vector", "knn_scan", None),
            ("bench_vector_all", "gorca-vector", "knn_scan", None),
            ("bench_content_host", "gorca-content", "scan", None),
            ("bench_content_all", "gorca-content", "scan", None),
        ]:
            env_extra = {"GORCA_CPU_DISABLE": "all"} if name.endswith("_all") else None
            cmd = ["cargo", "bench", "-p", pkg, "--bench", bench, "--",
                   "--sample-size", "10", "--warm-up-time", "0.2", "--measurement-time", "0.5"]
            if filt:
                cmd.append(filt)
            st = run_step(name, cmd, 900, env_extra=env_extra)
            benches[name] = {"step": st, "times": criterion_times(st["log"])}
    else:
        benches = {"skipped": True}

    # Portable CB-6 A/B (host numbers come from the nested content runner).
    portable_perf = {}
    for tname, marker in [
        ("cb6_fused_scan_and_semantic_alt", "GATE_CB6_SCAN "),
        ("cb6_content_runtime_build_and_warm_query", "GATE_CB6_RUNTIME "),
    ]:
        st = run_step(
            f"portable_{tname}",
            ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "content_perf",
             "--", "--ignored", "--exact", "--nocapture", "--test-threads=1", tname],
            900,
            env_extra={"GORCA_CPU_DISABLE": "all"},
        )
        mk = find_markers(st["log"], marker)
        portable_perf[tname] = {"step": st, "marker": mk[-1] if mk else None}

    # ---------------------------------------------------------------- canary sweep
    canary_scan = {}
    tokens_bytes = [t.encode() for t in CANARY_TOKENS]
    for label, path in [
        ("weights_fixture", FIXTURE),
        ("weights_eval_report", WEIGHTS_REPORT),
    ]:
        try:
            data = Path(path).read_bytes()
            hits = [t for t, b in zip(CANARY_TOKENS, tokens_bytes) if b in data]
            canary_scan[label] = {"path": str(path), "bytes": len(data), "hits": hits}
        except OSError:
            canary_scan[label] = {"path": str(path), "hits": ["<missing>"]}
    if repro.get("step") and (RUN_DIR / "weights-repro" / "gorca_weights_v1.gwgt").exists():
        data = (RUN_DIR / "weights-repro" / "gorca_weights_v1.gwgt").read_bytes()
        canary_scan["weights_repro_pack"] = {
            "bytes": len(data),
            "hits": [t for t, b in zip(CANARY_TOKENS, tokens_bytes) if b in data],
        }
    log_scan = {}
    for name, st in steps.items():
        if not isinstance(st, dict) or not st.get("log"):
            continue
        try:
            text = Path(st["log"]).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        hits = [t for t in CANARY_TOKENS if t in text]
        if hits:
            log_scan[name] = hits
    canary_scan["step_log_leaks"] = log_scan
    nested_leaks = (nested or {}).get("conditions", {}).get("canary_log_leaks")
    canary_scan["nested_content_log_leaks"] = nested_leaks
    canary_ok = (
        not canary_scan["weights_fixture"]["hits"]
        and not canary_scan["weights_eval_report"]["hits"]
        and (args.quick or args.skip_training or not canary_scan.get("weights_repro_pack", {}).get("hits", []))
        and not log_scan
        and not (nested_leaks or {})
    )

    # ---------------------------------------------------------------- gate assembly
    content_gates = (nested or {}).get("gates", {}) if nested else {}
    nested_ok = nested is not None

    # LC-G1
    lc1_ok_tests, lc1_map = all_tests_pass(layer_tests, [
        "contract_table_is_complete_unique_and_sorted",
        "frozen_versions_match_the_adr",
        "defaults_are_off_and_json_rejects_unknown_keys",
        "effective_rules_follow_the_adr_table",
        "state_machine_matches_the_adr_table_exhaustively",
        "registry_order_state_counters_and_swap",
        "standard_l0_l7_chain_validates_and_orders_deterministically",
        "empty_duplicate_and_too_many_layers_are_rejected",
        "missing_layers_and_missing_required_kinds_are_rejected",
        "self_edges_and_cycles_are_rejected_cycle_before_direction",
        "upward_and_forbidden_edges_are_rejected",
        "dependency_table_matches_the_adr_samples",
        "no_advisory_output_feeds_truth",
        "only_owning_truth_layers_write_truth_surfaces",
        "advisory_origin_checks_every_family",
    ])
    lc1_ok = suite_ok(steps["layer_tests"], layer_summary) and lc1_ok_tests and xtask_ok
    gates["LC-G1"] = {
        "title": "Layer contracts/DAG conformance, registry/swap and xtask rules",
        **gate(
            "pass" if lc1_ok else "fail",
            None if lc1_ok else "layer suite, required contract/DAG/truth/swap tests, or xtask rules failed",
            {
                "layer_summary": layer_summary,
                "tests": lc1_map,
                "xtask": xtask_gates,
                "layer_evidence": layer_tests,
            },
        ),
    }

    # LC-G2
    truth_ok, truth_map = all_tests_pass(layer_tests, [
        "no_advisory_output_feeds_truth",
        "only_owning_truth_layers_write_truth_surfaces",
        "advisory_origin_checks_every_family",
    ])
    cb2 = content_gates.get("CB-2", {})
    cb2_ok = cb2.get("status") == "pass"
    lc2_ok = truth_ok and suite_ok(steps["layer_tests"], layer_summary) and cb2_ok and suite_ok(
        nested_steps.get("represent_tests"), represent_summary
    ) if nested_ok else False
    gates["LC-G2"] = {
        "title": "Truth separation and 0.6/0.7 golden/export invariance",
        **gate(
            "pass" if lc2_ok else ("partial" if truth_ok and not nested_ok else "fail"),
            None if lc2_ok else ("content leg missing (nested runner skipped/failed)" if truth_ok and not nested_ok else "truth separation or golden invariance failed"),
            {
                "truth_tests": truth_map,
                "content_gate_CB2": {"status": cb2.get("status"), "measurements": cb2.get("measurements")},
                "represent_summary": represent_summary,
                "nested_result": str(nested_path) if nested_path else None,
            },
        ),
    }

    # LC-G3 / privacy sweep
    layer_privacy_ok, layer_privacy_map = all_tests_pass(layer_tests, [
        "eligibility_gate_excludes_every_sensitive_context",
        "redaction_keeps_the_sensitive_marker_and_never_leaks_the_value",
        "scope_key_file_component_is_hex_and_text_free",
        "only_normal_and_restricted_with_grant_are_optional_eligible",
        "classes_fail_closed_to_secret",
    ])
    exp_privacy_ok, exp_privacy_map = all_tests_pass(exp_tests, [
        "v1_round_trip_is_deterministic_and_text_free",
        "scope_hmac_is_keyed_deterministic_and_never_contains_raw_scope",
        "private_file_writer_uses_0600_and_keeps_previous_generation",
        "explain_is_ranked_and_never_contains_text_fields",
        "reset_clears_aggregates_and_dropped_counts_saturate",
    ])
    core_exp_privacy_ok, core_exp_privacy_map = all_tests_pass(core_exp_tests, [
        "experience_collects_nothing_when_off_and_gates_private_or_secret_nodes",
        "checkpoint_round_trips_and_reset_all_removes_scopes",
        "bounded_ring_drops_oldest_and_counts_drops",
    ])
    weights_privacy_ok, weights_privacy_map = all_tests_pass(content_tests, [
        "fixture_pack_is_valid_golden_and_contains_no_user_data_canary",
        "pack_parse_does_not_hold_payload_arcs_or_execute_code",
    ])
    core_repr_privacy_ok, core_repr_privacy_map = all_tests_pass(core_repr_tests, [
        "privacy_canaries_get_no_vectors_and_stay_out_of_rankings_and_diagnostics",
        "document_x5_meta_redacts_unmarked_nodes_and_blocks_keys_vectors",
        "learned_weights_pack_activates_related_v3_and_falls_back_closed_form",
    ])
    map_privacy_ok, map_privacy_map = all_tests_pass(map_tests, [
        "bounds_nonfinite_and_cancellation_fail_closed",
    ])
    layer_marker_ok = (
        privacy_marker is not None
        and privacy_marker.get("checkpoint_canary_hits") == 0
        and privacy_marker.get("weights_canary_hits") == 0
        and privacy_marker.get("checkpoint_file_mode") == "600"
        and privacy_marker.get("checkpoint_dir_mode") == "700"
        and privacy_marker.get("reset_removed_checkpoint") is True
        and privacy_marker.get("cold_start_baseline") is True
    )
    map_marker_debug_ok = map_marker is not None and map_marker.get("debug_canary_hits") == 0
    cb3 = content_gates.get("CB-3", {})
    cb3_ok = cb3.get("status") == "pass"
    safe_core_ok, safe_core_map = all_tests_pass(core_repr_tests, [
        "experimental_flags_respect_dependencies_and_safe_mode",
    ])
    safe_cfg_ok, safe_cfg_map = all_tests_pass(config_tests, [
        "schema12_flags_default_off_and_effective_rules_hold",
    ])
    lc3_ok = (
        suite_ok(steps["layer_tests"], layer_summary)
        and suite_ok(steps["exp_tests"], exp_summary)
        and layer_privacy_ok and exp_privacy_ok and core_exp_privacy_ok
        and weights_privacy_ok and core_repr_privacy_ok and map_privacy_ok
        and layer_marker_ok and map_marker_debug_ok and canary_ok
        and cb3_ok and safe_core_ok and safe_cfg_ok
    )
    gates["LC-G3"] = {
        "title": "Privacy canaries, excluded contexts, flag-off/off state, safe mode, reset, 0600 checkpoint",
        **gate(
            "pass" if lc3_ok else "fail",
            None if lc3_ok else "a privacy canary, excluded-context, checkpoint mode/reset, or flag-off check failed",
            {
                "layer_privacy": layer_privacy_map,
                "exp_privacy": exp_privacy_map,
                "core_experience_privacy": core_exp_privacy_map,
                "weights_privacy": weights_privacy_map,
                "core_representation_privacy": core_repr_privacy_map,
                "map_privacy": map_privacy_map,
                "gate_layer_privacy": privacy_marker,
                "canary_sweep": canary_scan,
                "safe_mode_core": safe_core_map,
                "safe_mode_config": safe_cfg_map,
                "content_CB3": {"status": cb3.get("status"), "reason": cb3.get("reason")},
                "layer_tests_log": steps["layer_tests"]["log"],
            },
        ),
    }

    # LC-G4
    key_to_speech = None
    nested_manual = (nested or {}).get("manual_checks", {}) if nested else {}
    if isinstance(nested_manual.get("key_to_speech_AB"), dict):
        key_to_speech = nested_manual["key_to_speech_AB"].get("measurement")
    k2s_ok = (
        key_to_speech is not None
        and key_to_speech.get("baseline_key_to_speech_p99_ms", 999) < 15.0
        and key_to_speech.get("loaded_key_to_speech_p99_ms", 999) < 15.0
        and key_to_speech.get("abs_delta_p99_ms", 999) <= 0.5
    )
    k2s_target_ok = (
        key_to_speech is not None
        and key_to_speech.get("abs_delta_p99_ms", 999) <= 0.2
    )
    map_budget_ok = (
        map_marker is not None
        and map_marker.get("dim") == 512
        and map_marker.get("items") == 2000
        and map_marker.get("items_10k") == 10000
        and map_marker.get("build_2k_ok") is True
        and map_marker.get("build_10k_ok") is True
        and map_marker.get("update_2k_ok") is True
        and map_marker.get("update_10k_ok") is True
        and map_marker.get("build_ok") is True
        and map_marker.get("update_ok") is True
    )
    map_budget_failures = []
    if map_marker is None:
        map_budget_failures.append("SOM D=512 gate marker missing")
    else:
        if map_marker.get("dim") != 512:
            map_budget_failures.append(f"SOM measured at dim={map_marker.get('dim')} instead of D=512")
        for key, target_key, label in [
            ("build_2k_ok", "build_2k_target_ms", "build 2k"),
            ("build_10k_ok", "build_10k_target_ms", "build 10k"),
            ("update_2k_ok", "update_2k_target_ms", "update 2k"),
            ("update_10k_ok", "update_10k_target_ms", "update 10k"),
        ]:
            if map_marker.get(key) is not True:
                measured = map_marker.get(key.replace("_ok", "_p95_ms"))
                target = map_marker.get(target_key)
                map_budget_failures.append(
                    f"SOM D=512 {label} p95 {measured} ms over target {target} ms"
                )
    map_budget_reason = "; ".join(map_budget_failures)
    predict_budget_ok = privacy_marker is not None and privacy_marker.get("predict_ok") is True
    lc4_unmeasured = []
    if not k2s_ok:
        lc4_unmeasured.append("key-to-speech A/B missing or over 15 ms p99 / 0.5 ms delta ceiling")
    elif not k2s_target_ok:
        lc4_unmeasured.append(
            "key->speech delta p99 "
            f"{key_to_speech.get('abs_delta_p99_ms'):.3f} ms missed 0.2 ms target "
            "(0.5 ms ceiling met under load)"
        )
    lc4_unmeasured.append("full chooser suggestion query p99 (warm <=10 ms, 50 ms deadline) is not separately measured; heuristic rank p99 is measured")
    lc4_unmeasured.append("checkpoint save reader-stall latency is not separately measured (blocking-thread tests only)")
    lc4_measured_ok = k2s_ok and map_budget_ok and predict_budget_ok
    gates["LC-G4"] = {
        "title": "Latency/budgets: key->speech, suggestion/predict, SOM D=512 2k/10k build/update, content deadlines",
        **gate(
            "partial" if lc4_measured_ok else "fail",
            "; ".join(lc4_unmeasured) if lc4_measured_ok else (
                f"a measured latency budget failed or was missing: {map_budget_reason}" if map_budget_reason else "a measured latency budget failed or was missing"
            ),
            {
                "key_to_speech_AB": key_to_speech,
                "som_map_marker": map_marker,
                "predict_marker": privacy_marker,
                "unmeasured": lc4_unmeasured,
                "content_CB6": {
                    "status": content_gates.get("CB-6", {}).get("status"),
                    "reason": content_gates.get("CB-6", {}).get("reason"),
                },
            },
        ),
    }

    # LC-G5 (experience quality / determinism / cold start / explain / neutral off)
    exp_quality_ok, exp_quality_map = all_tests_pass(exp_tests, [
        "cold_start_preserves_baseline_order_and_is_deterministic",
        "ties_resolve_by_command_id_ascending",
        "frequency_recency_transition_and_outcome_reorder_candidates",
        "recency_decays_with_half_life_and_caps",
        "context_overflow_folds_to_coarse_then_mode_and_stays_bounded",
        "byte_budget_is_enforced_for_dense_contexts",
        "invalid_event_is_rejected_fail_closed",
        "explain_is_ranked_and_never_contains_text_fields",
    ])
    core_quality_ok, core_quality_map = all_tests_pass(core_exp_tests, [
        "suggestions_are_baseline_when_off_or_cold_and_adaptive_with_explain_when_data_exists",
        "suggestion_source_validates_command_table_and_context",
        "suggestions_enter_runs_command_through_chooser_effect_and_records_chooser_event",
        "flag_off_and_enabled_cold_start_navigation_outputs_are_identical",
    ])
    lc5_unmeasured = [
        "offline held-out replay top-1/top-3/MRR with 95% bootstrap CI vs static baseline is not present in 0.8.0 (no replay corpus/helper in gorca-exp/tools); model-vs-heuristic comparison is deferred with the 0.9a model",
    ]
    lc5_ok = suite_ok(steps["exp_tests"], exp_summary) and suite_ok(steps["core_experience"], core_exp_summary) and exp_quality_ok and core_quality_ok
    gates["LC-G5"] = {
        "title": "Experience heuristics determinism, cold start, explain, and replay quality status",
        **gate(
            "partial" if lc5_ok else "fail",
            "; ".join(lc5_unmeasured) if lc5_ok else "experience heuristic determinism/cold-start/explain tests failed",
            {
                "exp_tests": exp_quality_map,
                "core_experience_tests": core_quality_map,
                "exp_summary": exp_summary,
                "core_exp_summary": core_exp_summary,
                "unmeasured": lc5_unmeasured,
            },
        ),
    }

    # LC-G6
    map_quality_ok, map_quality_map = all_tests_pass(map_tests, [
        "grid_side_rule_is_exact_and_bounded",
        "build_is_deterministic_and_golden_on_small_fixture",
        "cold_start_empty_small_and_degenerate_fall_back",
        "bounds_nonfinite_and_cancellation_fail_closed",
        "metrics_trust_and_convergence_properties",
        "anchored_update_keeps_cells_within_hysteresis_and_counts_mutations",
        "grid_navigation_skips_empty_cells_and_stops_at_edges",
    ])
    core_map_ok, core_map_map = all_tests_pass(core_map_tests, [
        "worker_builds_within_budget_tracks_layer_drops_and_recovers_from_panic_and_timeout",
        "small_data_returns_explicit_fallback_with_zero_map_bytes",
        "ready_map_chooser_uses_live_labels_skips_secrets_filters_and_jumps",
        "map_chooser_closes_and_cache_clears_on_privacy_revocation",
        "disabled_map_is_stable_and_missing_map_falls_back_explicitly",
    ])
    lc6_unmeasured = [
        "quality metrics are measured and properties asserted, but no comparison against the 2026-10-12 QE/TE/trust baseline fixture (and no public Python SOM reference file) is available",
    ]
    lc6_ok = (
        suite_ok(steps["map_tests"], map_summary)
        and suite_ok(steps["core_map"], core_map_summary)
        and map_quality_ok and core_map_ok and map_budget_ok and map_marker_debug_ok
    )
    gates["LC-G6"] = {
        "title": "SOM goldens/determinism, anchored hysteresis, fallbacks, nav, privacy, D=512 2k/10k build/update budgets, worker deadlines",
        **gate(
            "partial" if lc6_ok else "fail",
            "; ".join(lc6_unmeasured) if lc6_ok else (
                f"SOM D=512 budget check failed: {map_budget_reason}" if map_budget_reason else "SOM/map golden, determinism, fallback, navigation, deadline, or budget check failed"
            ),
            {
                "map_tests": map_quality_map,
                "core_map_tests": core_map_map,
                "map_summary": map_summary,
                "core_map_summary": core_map_summary,
                "gate_layer_map": map_marker,
                "unmeasured": lc6_unmeasured,
            },
        ),
    }

    # LC-G7
    weights_codec_ok, weights_codec_map = all_tests_pass(content_tests, [
        "pack_roundtrip_deterministic_layout_and_checksum",
        "pack_rejects_magic_version_kind_flags_and_header_length",
        "pack_rejects_truncation_at_every_prefix_and_extra_trailing_bytes",
        "pack_rejects_tampered_tensor_and_trailer_checksum_mismatch",
        "pack_rejects_nonfinite_tensor_even_with_valid_checksum",
        "pack_rejects_nonzero_padding_and_misaligned_or_overlapping_tensors",
        "pack_rejects_oversize_and_own_cap",
        "pack_header_validation_is_fail_closed",
        "pack_similarity_table_rejects_uncalibrated_and_wrong_version",
        "pack_tensor_table_rejects_unknown_shapes_and_duplicates",
        "fixture_pack_is_valid_golden_and_contains_no_user_data_canary",
        "similarity_v2_is_unchanged_and_v3_table_fails_closed_when_uncalibrated",
    ])
    learned_ok, learned_map = all_tests_pass(content_tests, [
        "fixed_matrix_goldens_match_python_reference",
        "fixture_pack_builds_learned_operators_and_projects_deterministically",
        "learned_mask_ceiling_and_effective_threshold_are_bounded",
        "learned_rank_and_semantic_alt_are_deterministic_and_fail_closed",
        "learned_operator_validation_rejects_missing_tensors_and_bad_values",
        "learned_enrichment_rejects_invalid_query_and_handles_missing_views",
    ])
    w1_in = (w1 or {}).get("in_sample") or {}
    w1_held = (w1 or {}).get("held_out") or {}
    w1_ci = w1_held.get("report_heldout_degraded_mrr10_delta_vs_no_enrich") or {}
    w1_in_met = w1 is not None and w1_in.get("met") is True
    w1_held_met = w1 is not None and w1_held.get("met") is True
    w1_no_enrich_met = w1 is not None and w1_held.get("no_enrich_gate_met") is True
    w1_qualified = w1 is not None and w1.get("pack_gate_qualified") is True
    w1_schema_ok = w1 is not None and w1.get("schema") == "gorca.weights.gate.v2"
    weights_quality_ok = (
        w1_schema_ok
        and w1_in_met
        and w1_held_met
        and w1_no_enrich_met
        and w1_qualified
        and suite_ok(steps["weights_gates"], weights_summary)
    )
    weights_quality_reason = ""
    if w1 is None:
        weights_quality_reason = "GATE_W1 held-out/in-sample marker missing"
    elif not w1_schema_ok:
        weights_quality_reason = f"GATE_W1 schema {w1.get('schema')!r} is not gorca.weights.gate.v2"
    elif not (w1_in_met and w1_held_met and w1_no_enrich_met and w1_qualified):
        weights_quality_reason = (
            "held-out quality gate not met (pack must not ship/enable): "
            f"in_sample_met={w1_in_met} held_out_structural_met={w1_held.get('structural_checks_met')} "
            f"held_out_met={w1_held_met} no_enrich_gate_met={w1_no_enrich_met} "
            f"pack_gate_qualified={w1_qualified}; held-out degraded MRR@10 delta vs no-enrichment "
            f"mean={w1_ci.get('mean')} 95% CI [{w1_ci.get('ci95_low')}, {w1_ci.get('ci95_high')}] "
            f"n={w1_ci.get('n')}"
        )
    elif not suite_ok(steps["weights_gates"], weights_summary):
        weights_quality_reason = "weights_gates test process did not pass"
    artifact_sha = sha256_file(FIXTURE) if FIXTURE.exists() else None
    artifact_ok = artifact_sha == WEIGHTS_SHA and FIXTURE.stat().st_size == WEIGHTS_BYTES
    daemon_weights_ok, daemon_weights_map = all_tests_pass(daemon_weights_tests, [
        "verify_prints_metadata_only",
        "verify_json_and_default_path_are_metadata_only",
        "verify_fails_closed_on_missing_invalid_and_no_path",
    ])
    verify_json = cli["weights"].get("parsed_json") or {}
    cli_weights_ok = (
        cli["weights"].get("verify_text", {}).get("exit_code") == 0
        and cli["weights"].get("verify_json", {}).get("exit_code") == 0
        and verify_json.get("sha256") == WEIGHTS_SHA
        and verify_json.get("bytes") == WEIGHTS_BYTES
        and verify_json.get("pack_id") == "gorca-own-weights-v1"
        and verify_json.get("similarity_version") == "similarity.v3"
        and cli["weights"].get("tampered", {}).get("exit_code") not in (None, 0)
        and cli["weights"].get("invalid", {}).get("exit_code") not in (None, 0)
        and cli["weights"].get("missing", {}).get("exit_code") not in (None, 0)
        and not any(t in text_of(cli["weights"].get("verify_text", {})) for t in ["CANARY", "Garden"])
    )
    repro_ok = (
        not repro.get("skipped")
        and repro.get("byte_identical") is True
        and repro.get("sha_matches_fixture") is True
        and repro.get("report_pack_sha256") == WEIGHTS_SHA
    )
    weights_nonquality_ok = (
        weights_codec_ok and learned_ok and artifact_ok
        and daemon_weights_ok and cli_weights_ok and canary_ok and repro_ok
    )
    lc7_ok = (
        nested_ok
        and suite_ok(nested_steps.get("content_tests"), content_summary)
        and weights_nonquality_ok
        and weights_quality_ok
    )
    lc7_partial = (
        nested_ok
        and w1_schema_ok
        and suite_ok(nested_steps.get("content_tests"), content_summary)
        and weights_codec_ok and learned_ok and artifact_ok
        and daemon_weights_ok and cli_weights_ok and canary_ok
        and (not weights_quality_ok or not repro_ok)
    )
    if lc7_ok:
        lc7_reason = None
    elif lc7_partial:
        parts = []
        if not weights_quality_ok:
            parts.append(weights_quality_reason or "weights quality gate failed")
        if not repro_ok:
            parts.append("training repro skipped or did not match fixture hash")
        lc7_reason = "; ".join(parts)
    else:
        lc7_reason = "weights codec/CLI/fallback/reproducibility check failed"
    gates["LC-G7"] = {
        "title": "Weights pack codec/checksum, reproducibility, fallback, held-out vs in-sample v2/v3 quality metrics",
        **gate(
            "pass" if lc7_ok else ("partial" if lc7_partial else "fail"),
            lc7_reason,
            {
                "gate_w1": w1,
                "quality_gate": {
                    "schema": (w1 or {}).get("schema"),
                    "in_sample_met": w1_in_met,
                    "held_out_met": w1_held_met,
                    "held_out_structural_checks_met": w1_held.get("structural_checks_met"),
                    "held_out_no_enrich_gate_met": w1_no_enrich_met,
                    "held_out_degraded_mrr10_delta_vs_no_enrich": w1_ci,
                    "pack_gate_qualified": w1_qualified,
                    "gate_met": weights_quality_ok,
                    "weights_gates_step": steps["weights_gates"],
                    "weights_gates_summary": weights_summary,
                    "note": "in-sample (train clusters 0,2,4,6) metrics are training-selected and cannot qualify the pack; only held-out metrics plus the no-enrichment degraded CI qualify LC-G7",
                },
                "weights_codec_tests": weights_codec_map,
                "learned_tests": learned_map,
                "daemon_weights_tests": daemon_weights_map,
                "fixture": {"sha256": artifact_sha, "bytes": FIXTURE.stat().st_size if FIXTURE.exists() else None},
                "reproducibility": repro,
                "cli": {k: v for k, v in cli["weights"].items() if k != "parsed_json"} | {"parsed": verify_json},
                "canary_sweep": canary_scan,
                "unmeasured": [] if repro_ok else ["reproducible seed training run not executed or did not match the fixture hash"],
            },
        ),
    }

    # LC-G8
    lc8_req = {
        "experience_worker_fault": ["worker_drains_events_updates_policy_and_restarts_after_fault", "corrupt_checkpoint_fails_closed_to_baseline_without_overwriting", "checkpoint_round_trips_and_reset_all_removes_scopes", "bounded_ring_drops_oldest_and_counts_drops"],
        "map_worker_deadline_panic": ["worker_builds_within_budget_tracks_layer_drops_and_recovers_from_panic_and_timeout", "small_data_returns_explicit_fallback_with_zero_map_bytes"],
        "representation_deadlines_fault": ["related_build_checks_cancel_revision_and_worker_deadlines", "content_build_is_deterministic_partial_and_respects_cancel_and_deadlines", "content_query_deadline_and_runtime_counters_and_gauges", "supervised_worker_recovers_after_panicked_and_stalled_worker_tasks", "outer_worker_supervisor_restarts_after_supervisor_exit", "revocation_cancels_active_and_pending_jobs_and_observes_detached_blocking_stop"],
        "weights_fallback": ["learned_weights_pack_activates_related_v3_and_falls_back_closed_form"],
    }
    lc8_maps = {}
    lc8_all_ok = True
    for label, needles in lc8_req.items():
        source = {
            "experience_worker_fault": core_exp_tests,
            "map_worker_deadline_panic": core_map_tests,
            "representation_deadlines_fault": core_repr_tests,
            "weights_fallback": core_repr_tests,
        }[label]
        ok, m = all_tests_pass(source, needles)
        lc8_maps[label] = m
        lc8_all_ok = lc8_all_ok and ok
    lc8_unmeasured = [
        "SIGSTOP/SIGKILL of a subprocess and disk-full checkpoint write are not injected by the 0.8 evidence suite; worker panic/abort, expired deadlines, corrupt/truncated/future checkpoints, revocation and bounded queues are covered",
        "NaN training/divergence rollback is a 0.9a model item (no recurrent model in 0.8.0)",
    ]
    gates["LC-G8"] = {
        "title": "Fault injection, backpressure, cancellation and fallback",
        **gate(
            "partial" if lc8_all_ok else "fail",
            "; ".join(lc8_unmeasured) if lc8_all_ok else "experience/map/representation fault, deadline, cancellation, or fallback test failed",
            {
                "tests": lc8_maps,
                "unmeasured": lc8_unmeasured,
            },
        ),
    }

    # LC-G9
    lc9_exp_ok, lc9_exp_map = all_tests_pass(exp_tests, [
        "explain_is_ranked_and_never_contains_text_fields",
    ])
    lc9_map_ok, lc9_map_map = all_tests_pass(map_tests, [
        "bounds_nonfinite_and_cancellation_fail_closed",
        "grid_navigation_skips_empty_cells_and_stops_at_edges",
    ])
    lc9_core_ok, lc9_core_map = all_tests_pass(core_exp_tests, [
        "suggestions_are_baseline_when_off_or_cold_and_adaptive_with_explain_when_data_exists",
    ])
    lc9_unmeasured = [
        "no single per-result explain record for learned weights semantic-alt is verified; pack id/version/sha diagnostics and ranking params_version are covered instead",
    ]
    lc9_ok = lc9_exp_ok and lc9_map_ok and lc9_core_ok and privacy_marker is not None and privacy_marker.get("explain_text_free") is True
    gates["LC-G9"] = {
        "title": "Explainability records and no raw content/scores spoken",
        **gate(
            "partial" if lc9_ok else "fail",
            "; ".join(lc9_unmeasured) if lc9_ok else "explain record/no-text/no-score check failed",
            {
                "exp_explain": lc9_exp_map,
                "map_explain": lc9_map_map,
                "core_explain": lc9_core_map,
                "privacy_marker": privacy_marker,
                "unmeasured": lc9_unmeasured,
            },
        ),
    }

    # LC-G10
    flag_off_ok, flag_off_map = all_tests_pass(core_exp_tests, [
        "flag_off_and_enabled_cold_start_navigation_outputs_are_identical",
        "suggestions_are_baseline_when_off_or_cold_and_adaptive_with_explain_when_data_exists",
    ])
    cb8 = content_gates.get("CB-8", {})
    cb8_ok = cb8.get("status") == "pass"
    off_transcript = (cb8.get("measurements") or {}).get("off_flag_transcript") if isinstance(cb8.get("measurements"), dict) else None
    cb8_off_ok = isinstance(off_transcript, dict) and off_transcript.get("counters_zero") is True
    config_safe_ok, config_safe_map = all_tests_pass(config_tests, [
        "schema12_flags_default_off_and_effective_rules_hold",
    ])
    core_safe_ok, core_safe_map = all_tests_pass(core_repr_tests, [
        "experimental_flags_respect_dependencies_and_safe_mode",
    ])
    safe_ok = config_safe_ok and core_safe_ok
    lc10_unmeasured = []
    if not (flag_off_ok and cb8_off_ok):
        lc10_unmeasured.append("flag-off transcript/counters check missing or failed")
    lc10_ok = flag_off_ok and cb8_ok and cb8_off_ok and safe_ok
    gates["LC-G10"] = {
        "title": "Output neutrality: flag-off identical, cold suggestion baseline, safe mode, no default auto speech",
        **gate(
            "pass" if lc10_ok else "fail",
            None if lc10_ok else "flag-off transcript/counters, cold-start suggestion equivalence, or safe-mode test failed",
            {
                "core_flag_off": flag_off_map,
                "content_CB8": {"status": cb8.get("status"), "off_flag_transcript": off_transcript},
                "config_safe_mode": config_safe_map,
                "core_safe_mode": core_safe_map,
                "note": "cold-start suggestion baseline title/first item and cold navigation spoken output are compared; full item-list byte equality is not separately asserted by the existing test",
            },
        ),
    }

    # CD / compute gates
    f32_tests = profiles
    profile_ok = True
    for pname, pdata in f32_tests.items():
        t_ok, _ = all_tests_pass(pdata["tests"], [
            "profile_invariants_hold",
            "every_tier_matches_the_portable_specification",
            "public_modules_work_for_a_consumer",
            "canonical_profile_bytes_are_independent_of_disable_list",
        ])
        profile_ok = profile_ok and suite_ok(pdata["step"], pdata["summary"], 4) and t_ok
    cpu_base_ok, _ = all_tests_pass(cpu_tests, [
        "every_tier_matches_the_portable_specification",
        "canonical_profile_bytes_are_independent_of_disable_list",
    ])
    fuzz_ok = True
    fuzz_summary = {}
    if fuzz.get("skipped"):
        fuzz_ok = False
        fuzz_summary = {"skipped": True}
    else:
        for name, data in fuzz.items():
            tests_ok, _ = all_tests_pass(data["tests"], ["screening_fuzz_100k_cases_match_canonical" if "vector" in name else "fused_scan_screening_fuzz_100k_cases_match_canonical"])
            fuzz_summary[name] = {
                "exit_code": data["step"]["exit_code"],
                "summary": data["summary"],
                "tests": data["tests"],
            }
            fuzz_ok = fuzz_ok and suite_ok(data["step"], data["summary"]) and tests_ok
    content_all_ok = suite_ok(steps["content_tests_all"], content_all_summary) and suite_ok(steps["vector_tests_all"], vector_all_summary)
    cd_t_ok = profile_ok and cpu_base_ok and suite_ok(steps["cpu_tests"], cpu_summary) and fuzz_ok and content_all_ok
    cd_bench_ok = any(
        isinstance(benches.get(n), dict) and benches[n].get("step", {}).get("exit_code") == 0 and benches[n].get("times")
        for n in ("bench_cpu", "bench_vector_host", "bench_content_host")
    ) if not benches.get("skipped") else False
    cd_t8_ok = fuzz_ok
    cd_b1_portable = portable_perf.get("cb6_fused_scan_and_semantic_alt", {}).get("marker")
    cd_b1_host = (content_gates.get("CB-6", {}).get("measurements") or {}).get("fused_scan_semantic_alt")
    cd_b1_runtime_portable = portable_perf.get("cb6_content_runtime_build_and_warm_query", {}).get("marker")
    cd_b1_runtime_host = (content_gates.get("CB-6", {}).get("measurements") or {}).get("runtime_build_warm_query")
    gates["CD-T1/T2/T8"] = {
        "title": "Compute kernels equivalence across disable profiles and 10^5 screening fuzz",
        **gate(
            "pass" if cd_t_ok else "fail",
            None if cd_t_ok else "a CPU profile, portable workspace/content run, or 10^5 screening fuzz check failed",
            {
                "cpu_summary": cpu_summary,
                "profiles": {
                    pname: {
                        "summary": pdata["summary"],
                        "tests": pdata["tests"],
                        "step": pdata["step"],
                    }
                    for pname, pdata in profiles.items()
                },
                "cpu_tests_log": steps["cpu_tests"]["log"],
                "vector_all_summary": vector_all_summary,
                "content_all_summary": content_all_summary,
                "fuzz": fuzz_summary,
            },
        ),
    }
    cb6_budget_failures = []
    cd_b1_host_scan10 = (
        ((cd_b1_host or {}).get("fused_lazy_scan") or {}).get("10k")
        if isinstance(cd_b1_host, dict) else None
    )
    for label, marker in (
        ("portable", cd_b1_portable),
        ("portable_runtime", cd_b1_runtime_portable),
        ("host", cd_b1_host),
        ("host_runtime", cd_b1_runtime_host),
    ):
        if not isinstance(marker, dict):
            continue
        for group_name in ("fused_lazy_scan", "cold_content_build", "warm_content_query"):
            group = marker.get(group_name)
            if not isinstance(group, dict):
                continue
            for size_key, row in group.items():
                if isinstance(row, dict) and row.get("pass") is False:
                    metric = "p99_ms" if "p99_ms" in row else "p95_ms"
                    cb6_budget_failures.append(
                        f"{label} {group_name}.{size_key} {metric} "
                        f"{row.get(metric)} ms > limit {row.get('limit_ms')} ms"
                    )
        semantic_alt = marker.get("semantic_alt_10k")
        if isinstance(semantic_alt, dict) and semantic_alt.get("pass") is False:
            cb6_budget_failures.append(
                f"{label} semantic_alt_10k p99_ms {semantic_alt.get('p99_ms')} ms > "
                f"limit {semantic_alt.get('limit_ms')} ms"
            )
    cd_b1_reason = (
        "CD-P (full PX-7 storm/typing-echo/browse profile) and full CD-B1 "
        "(x86-64-v3 vs default on PX-7 storm+key->speech) remain open; this run records "
        "caller/kernel bench numbers and portable-vs-host CB-6 A/B only"
    )
    if cb6_budget_failures:
        cd_b1_reason += "; CB-6 budget miss: " + "; ".join(cb6_budget_failures)
        if isinstance(cd_b1_host_scan10, dict):
            cd_b1_reason += (
                f" (host fused_lazy_scan.10k p99_ms {cd_b1_host_scan10.get('p99_ms')} ms, "
                f"pass={cd_b1_host_scan10.get('pass')})"
            )
    gates["CD-B1/bench"] = {
        "title": "Kernel/caller bench numbers and CD-P/CD-B1 status",
        **gate(
            "partial" if cd_bench_ok else "fail",
            cd_b1_reason,
            {
                "benches": benches,
                "cb6_host": cd_b1_host,
                "cb6_portable": cd_b1_portable,
                "cb6_runtime_host": cd_b1_runtime_host,
                "cb6_runtime_portable": cd_b1_runtime_portable,
                "cb6_budget_ok": not cb6_budget_failures,
                "cb6_budget_failures": cb6_budget_failures,
                "asm_report": str(ROOT / "docs/reports/2026-12-23-asm-simd-engineer-block08b2.md"),
                "block08b1_report": str(ROOT / "docs/reports/2026-12-23-asm-simd-engineer-block08b.md"),
                "cd_p": "open",
                "cd_b1": "partial (caller benches only in 0.8b2 report; full PX-7 storm/key->speech open)",
            },
        ),
    }

    # Schema 12
    schema_ok, schema_map = all_tests_pass(config_tests, [
        "schema10_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns",
        "schema11_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns",
        "schema12_flags_default_off_and_effective_rules_hold",
        "schema12_warnings_cover_experience_children_map_and_learned_weights",
        "semantic_flags_daemon_notice_at_startup_succeed_and_warn_dependencies",
    ])
    cli_cfg_ok = (
        cli["config"].get("warnings_exit") == 1
        and cli["config"].get("clean_exit") == 0
        and all(cli["config"].get("warning_checks", {}).values())
    )
    schema12_ok = schema_ok and cli_cfg_ok and suite_ok(nested_steps.get("config_tests"), config_summary)
    gates["SCHEMA-12"] = {
        "title": "Schema 12 migration (10/11->12), flags default off/effective/safe mode, config check warnings",
        **gate(
            "pass" if schema12_ok else "fail",
            None if schema12_ok else "schema 12 migration/effective/warning test or config CLI check failed",
            {
                "config_tests": schema_map,
                "config_summary": config_summary,
                "config_cli": cli["config"],
                "nested_result": str(nested_path) if nested_path else None,
            },
        ),
    }

    # N2 private session
    n2_ok = (
        nested_ok
        and nested_steps.get("content_n2", {}).get("exit_code") == 0
        and cb8_ok
        and (cb8.get("measurements") or {}).get("private_session") is not None
    )
    gates["N2"] = {
        "title": "Private-session N2 content/UI en/ru, canaries absent, flag-off transcript",
        **gate(
            "pass" if n2_ok else ("partial" if nested_ok and nested_steps.get("content_n2", {}).get("exit_code") == 0 else "fail"),
            None if n2_ok else "private-session N2 failed or CB-8 content leg missing",
            {
                "content_n2": nested_steps.get("content_n2"),
                "CB8": {"status": cb8.get("status"), "measurements": cb8.get("measurements")},
                "nested_result": str(nested_path) if nested_path else None,
            },
        ),
    }

    # X-5/X-6/X-10
    x5_ok, x5_map = all_tests_pass(secret_tests, [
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
    ])
    x10_ok, x10_map = all_tests_pass(core_repr_tests, [
        "privacy_canaries_get_no_vectors_and_stay_out_of_rankings_and_diagnostics",
        "document_x5_meta_redacts_unmarked_nodes_and_blocks_keys_vectors",
    ])
    x_ok = x5_ok and x10_ok and cb3_ok and canary_ok and suite_ok(nested_steps.get("core_secret_x5_x6"), secret_summary)
    gates["X5-X6-X10"] = {
        "title": "Secret-privacy X-5/X-6/X-10 canary sweep across core/content/representation",
        **gate(
            "pass" if x_ok else "fail",
            None if x_ok else "X-5/X-6/X-10 secret test, content CB-3, or canary log sweep failed",
            {
                "x5_x6": x5_map,
                "x10": x10_map,
                "secret_summary": secret_summary,
                "content_CB3": {"status": cb3.get("status"), "measurements": cb3.get("measurements")},
                "canary_sweep": canary_scan,
            },
        ),
    }

    # Counters/layer health
    counters_ok, counters_map = all_tests_pass(core_exp_tests, [
        "bounded_ring_drops_oldest_and_counts_drops",
        "worker_drains_events_updates_policy_and_restarts_after_fault",
        "checkpoint_round_trips_and_reset_all_removes_scopes",
    ])
    map_counters_ok, map_counters_map = all_tests_pass(core_map_tests, [
        "worker_builds_within_budget_tracks_layer_drops_and_recovers_from_panic_and_timeout",
        "small_data_returns_explicit_fallback_with_zero_map_bytes",
    ])
    layer_health_ok, layer_health_map = all_tests_pass(layer_tests, [
        "registry_order_state_counters_and_swap",
        "health_validation_catches_unsorted_and_duplicate",
    ])
    repr_counters_ok, repr_counters_map = all_tests_pass(core_repr_tests, [
        "related_runtime_cache_cold_build_query_revocation_and_counters",
        "content_query_deadline_and_runtime_counters_and_gauges",
    ])
    counters_all_ok = counters_ok and map_counters_ok and layer_health_ok and repr_counters_ok
    gates["COUNTERS-HEALTH"] = {
        "title": "Experience/map/content counters, diagnostics and layer health",
        **gate(
            "pass" if counters_all_ok else "fail",
            None if counters_all_ok else "a counters/diagnostics/layer-health test failed",
            {
                "experience": counters_map,
                "map": map_counters_map,
                "layer": layer_health_map,
                "representation": repr_counters_map,
            },
        ),
    }

    # ---------------------------------------------------------------- overall status
    statuses = [g["status"] for g in gates.values()]
    if any(s == "fail" for s in statuses):
        status = "FAIL"
    elif any(s == "partial" for s in statuses):
        status = "PARTIAL"
    else:
        status = "PASS"
    dirty = []
    try:
        dirty = subprocess.run(
            ["git", "status", "--short"], cwd=str(ROOT), capture_output=True, text=True, check=False
        ).stdout.splitlines()[:200]
    except OSError:
        pass
    head = ""
    try:
        head = subprocess.run(
            ["git", "rev-parse", "--short", "HEAD"], cwd=str(ROOT), capture_output=True, text=True, check=False
        ).stdout.strip()
    except OSError:
        pass
    result = {
        "adr": ["ADR-0038", "ADR-0039"],
        "kind": "gorca-block080-layers-gates",
        "schema": 1,
        "started_utc": started_utc,
        "generated_utc": utc(),
        "profile": profile,
        "quick": args.quick,
        "status": status,
        "gates": gates,
        "conditions": {
            "host": write_result.host_info(),
            "git_head": head,
            "git_dirty_lines": len(dirty),
            "gorca_binary": str(GORCA_BIN),
            "binary_exists": bin_ok,
            "nested_content_result": str(nested_path) if nested_path else None,
        },
        "steps": steps,
        "manual_checks": {
            "full_private_gtk_daemon": {
                "status": "partial",
                "reason": "0.8 runner uses private-session content N2 and in-process core tests; no new D-Bus/GTK surface is added by map/experience/weights",
            },
            "cd_p": {"status": "open", "reason": "no full PX-7 storm/typing-echo/browse profile in this run"},
            "cd_b1": {"status": "partial", "reason": "caller bench portable-vs-host A/B recorded; full PX-7/storm/key->speech v3 build open"},
            "checkpoint_reader_stall": {"status": "unmeasured"},
            "suggestion_query_p99": {"status": "unmeasured", "reason": "heuristic rank p99 measured; full chooser suggestion query path not separately timed"},
        },
        "artifacts": {
            "run_dir": str(RUN_DIR),
            "result_json": str(RUN_DIR / "gates-result.json"),
            "logs": {k: (v.get("log") if isinstance(v, dict) else v) for k, v in steps.items()},
        },
    }
    out_path = write_result.unique_path(str(RUN_DIR / "gates-result.json"))
    Path(out_path).write_text(json.dumps(result, indent=2, sort_keys=True), encoding="utf-8")
    print(f"[layer-gates] wrote {out_path} status={status}")
    print("[layer-gates] gates: " + ", ".join(f"{k}={v['status']}" for k, v in gates.items()))
    if status == "PASS":
        return 0
    if status == "PARTIAL":
        return 2
    return 1


if __name__ == "__main__":
    sys.exit(main())
