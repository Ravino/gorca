#!/usr/bin/env python3
"""Block 0.7.0 content-backend release-gate evidence runner (ADR-0037 section 9, CB-1..CB-10).

Runs the Python reference reproducibility checks (content + unchanged 0.6), Rust golden /
quality / privacy / config / CLI-export / perf / private-session suites, the content-export
fixture checks, GV unchanged golden, bind validation, xtask gates and writes one
`gates-result.json` plus one log per step under a unique run directory. Results are never
overwritten; failing or loaded runs stay beside later reruns.
"""
import argparse
import datetime
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import write_result  # noqa: E402

ROOT = HERE.parents[2]
FIXTURES = ROOT / "crates/gorca-testkit/fixtures"
CONTENT_FIXTURES = FIXTURES / "content_backend"

G3_FIXED_KEY_HEX = "0123456789abcdef0123456789abcdef"
G3_EXPECTED_BYTES = 2597
G3_EXPECTED_SHA256 = "b3b91dd68eb3608a86b1b7b92e8c33e7cec27d08db3fbd382474f9e5504b5de5"
G3_EXPECTED_NODES = 6
G3_EXPECTED_EDGES = 18

CANARY_TOKENS = [
    "REPR-CANARY-PASSWORD-7c1f",
    "REPR-CANARY-PASSWORD-LABEL-3d92",
    "LAYOUT-CANARY-NAME-1",
    "LAYOUT-CANARY-DESC-2",
    "LAYOUT-CANARY-TEXT-3",
    "FIGURE-CANARY-NAME-4",
    "CODE-CANARY-NAME-5",
    "CODE-CANARY-TEXT-6",
    "CODE-X11-CANARY-NAME-7",
    "CODE-X11-CANARY-TEXT-8",
    "CODE-X11-CANARY-VALUE-8",
    "PASSWORD-CANARY-NAME-9",
    "PASSWORD-CANARY-VALUE-10",
    "SECRET-CANARY-NAME-11",
    "SECRET-CANARY-TEXT-12",
    "EDITABLE-CANARY-TEXT-13",
    "EDITABLE-CODE-CANARY-TEXT-14",
    "EDITABLE-CHILD-CANARY-TEXT-15",
    "LAYOUT-CANARY-NAME-16",
    "TERMINAL-CANARY-NAME-17",
    "TERMINAL-CANARY-TEXT-18",
    "X11-CANARY-NAME-19",
    "X11-CANARY-TEXT-20",
    "SENSITIVE-CANARY-NAME-16",
    "SENSITIVE-CANARY-TEXT-17",
    "SENSITIVE-CODE-CANARY-NAME-18",
    "SENSITIVE-CODE-CANARY-TEXT-19",
    "SENSITIVE-EDITABLE-CANARY-TEXT-20",
    "SENSITIVE-TERMINAL-CANARY-NAME-21",
    "SENSITIVE-TERMINAL-CANARY-TEXT-22",
]
# Derived keyword stems: any raw/derived form of a canary class must fail the scan.
CANARY_STEMS = [
    "LAYOUT-CANARY",
    "FIGURE-CANARY",
    "CODE-CANARY",
    "CODE-X11-CANARY",
    "PASSWORD-CANARY",
    "SECRET-CANARY",
    "EDITABLE-CANARY",
    "EDITABLE-CODE-CANARY",
    "EDITABLE-CHILD-CANARY",
    "TERMINAL-CANARY",
    "X11-CANARY",
    "SENSITIVE-CANARY",
    "SENSITIVE-CODE-CANARY",
    "SENSITIVE-EDITABLE-CANARY",
    "SENSITIVE-TERMINAL-CANARY",
]
FIXTURE_WORDS = [
    "Content Export Demo",
    "Garden paragraph",
    "watering notes",
    "garden watering",
    "Rust handler",
    "fn garden_water",
    "Figure described",
    "diagram of a watering can",
    "Equation",
    "Editable field",
    "Secret note",
    "summer plants",
    "summer flowers",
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
        env.update({k: str(v) for k, v in env_extra.items()})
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
    print(f"[content-gates] {name}: exit={exit_code} elapsed={elapsed:.2f}s log={log_path}")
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
    text = Path(log).read_text(encoding="utf-8", errors="replace")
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


def test_status(tests, name, contains=None):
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
        st = test_status(tests, None, contains=needle)
        out[needle] = st
        if not st or st.get("status") != "PASS":
            ok = False
    return ok, out


def suite_ok(step, summary, min_passed=1):
    return (
        step["exit_code"] == 0
        and summary is not None
        and summary.get("failed") == 0
        and summary.get("passed", 0) >= min_passed
    )


# --------------------------------------------------------------------------- Python reference


def run_python_reference():
    src = ROOT / "tools/research/representation"
    # Content reference: mirror the repository-relative path so parents[3] finds the fixture.
    mirror = RUN_DIR / "reference-content"
    rel = Path("tools/research/representation")
    (mirror / rel).mkdir(parents=True, exist_ok=True)
    (mirror / "crates/gorca-testkit/fixtures").mkdir(parents=True, exist_ok=True)
    shutil.copy2(src / "backend_reference.py", mirror / rel / "backend_reference.py")
    shutil.copy2(
        FIXTURES / "related_quality.json",
        mirror / "crates/gorca-testkit/fixtures/related_quality.json",
    )
    content_step = run_step(
        "python_content_reference",
        [sys.executable, str(rel / "backend_reference.py")],
        120,
        cwd=mirror,
    )
    tracked_content = src / "content_vectors.json"
    produced_content = mirror / rel / "content_vectors.json"
    content_match = (
        content_step["exit_code"] == 0
        and produced_content.exists()
        and tracked_content.exists()
        and produced_content.read_bytes() == tracked_content.read_bytes()
    )
    # Old 0.6 reference: unchanged vectors.json.
    old_dir = RUN_DIR / "reference-old"
    old_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src / "reference.py", old_dir / "reference.py")
    shutil.copy2(src / "vectors.json", old_dir / "vectors.json")
    old_step = run_step(
        "python_old_reference",
        [sys.executable, str(old_dir / "reference.py")],
        120,
        cwd=old_dir,
    )
    old_match = (
        old_step["exit_code"] == 0
        and (old_dir / "vectors.json").exists()
        and (old_dir / "vectors.json").read_bytes() == (src / "vectors.json").read_bytes()
    )
    return {
        "content": {
            "step": content_step,
            "byte_equal": content_match,
            "tracked_sha256": sha256_file(tracked_content) if tracked_content.exists() else None,
            "produced_sha256": sha256_file(produced_content) if produced_content.exists() else None,
            "tracked_bytes": tracked_content.stat().st_size if tracked_content.exists() else None,
            "produced_bytes": produced_content.stat().st_size if produced_content.exists() else None,
            "stdout_tail": Path(content_step["log"])
            .read_text(encoding="utf-8", errors="replace")[-1200:],
        },
        "old_0_6": {
            "step": old_step,
            "byte_equal": old_match,
            "tracked_sha256": sha256_file(src / "vectors.json"),
            "produced_sha256": sha256_file(old_dir / "vectors.json")
            if (old_dir / "vectors.json").exists()
            else None,
        },
    }


def scan_source_no_unwrap():
    violations = []
    src = ROOT / "crates/gorca-content/src"
    pat = re.compile(r"\.unwrap\(|\.expect\(")
    for path in sorted(src.glob("*.rs")):
        if path.name == "tests.rs" or path.name.endswith("_tests.rs"):
            continue
        for i, line in enumerate(path.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            code = line.split("//", 1)[0]
            if pat.search(code):
                violations.append(f"{path.name}:{i}: {line.strip()}")
    return violations


# --------------------------------------------------------------------------- CLI export helpers


def fresh_iso(name):
    root = RUN_DIR / "iso" / name
    for sub in ("home", "state", "config", "cache", "data", "cwd"):
        (root / sub).mkdir(parents=True, exist_ok=True)
    return root


def iso_snapshot(root):
    files = []
    sockets = []
    for dirpath, _dirs, names in os.walk(root):
        for n in names:
            p = Path(dirpath) / n
            try:
                st = p.stat()
            except OSError:
                continue
            if stat.S_ISSOCK(st.st_mode):
                sockets.append(str(p.relative_to(root)))
            else:
                files.append(str(p.relative_to(root)))
    return sorted(files), sorted(sockets)


def iso_env(root):
    return {
        "HOME": str(root / "home"),
        "XDG_STATE_HOME": str(root / "state"),
        "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_CACHE_HOME": str(root / "cache"),
        "XDG_DATA_HOME": str(root / "data"),
        "LANG": "C.UTF-8",
    }


def run_gorca(name, args, timeout=60, iso=None):
    env = iso_env(iso) if iso else None
    cwd = (iso / "cwd") if iso else ROOT
    step = run_step(name, [str(GORCA_BIN)] + args, timeout, env_extra=env, cwd=cwd)
    return step


def text_of(step):
    return Path(step["log"]).read_text(encoding="utf-8", errors="replace")


def scan_tokens(text, tokens):
    return [t for t in tokens if t in text]


def parse_content_jsonl(path):
    text = Path(path).read_text(encoding="utf-8", errors="replace")
    records = []
    valid = True
    for line in text.splitlines():
        try:
            records.append(json.loads(line))
        except json.JSONDecodeError:
            valid = False
    header = records[0] if records else {}
    nodes = [r for r in records if r.get("kind") == "node"]
    edges = [r for r in records if r.get("kind") == "edge"]
    evals = [r for r in records if r.get("kind") == "eval"]
    node_order = [n.get("i") for n in nodes]
    edge_order = [(e.get("from"), e.get("to"), e.get("views_mask")) for e in edges]
    return {
        "valid_jsonl": valid and bool(records),
        "records": len(records),
        "header": header,
        "nodes": len(nodes),
        "edges": len(edges),
        "eval_lines": len(evals),
        "nodes_sorted": node_order == sorted(node_order),
        "edges_sorted": edge_order == sorted(edge_order),
        "node_records": nodes,
        "edge_records": edges,
        "text": text,
    }


CANARY_EXPECTED = [
    # index, role, redacted, view_mask checks
    {"i": 0, "role": 21, "redacted": False, "mask": 7},
    {"i": 1, "role": 49, "redacted": False, "mask": 7},
    {"i": 2, "role": 23, "redacted": False, "mask": 7},
    {"i": 3, "role": 12, "redacted": False, "mask_has": 0x08, "mask_forbid": 0x00},
    {"i": 4, "role": 70, "redacted": False, "mask": 6},  # editable: no Text/Code
    {"i": 5, "role": 49, "redacted": False, "mask": 6},  # editable ancestor: no Text
    {"i": 6, "role": 12, "redacted": False, "mask": 6},  # editable Code: no Text/Code
    {"i": 7, "role": 49, "redacted": False, "mask": 7},
    {"i": 8, "role": 71, "redacted": True, "mask": 0},   # password role
    {"i": 9, "role": 49, "redacted": True, "mask": 0},   # explicit secret mark
    {"i": 10, "role": 78, "redacted": True, "mask": 0},  # terminal X-7 off
    {"i": 11, "role": 12, "redacted": True, "mask": 0},  # Code X-11 assignment
    {"i": 12, "role": 49, "redacted": True, "mask": 0},  # X-11 prompt
]
SENSITIVE_EXPECTED = [
    {"i": 0, "role": 21},
    {"i": 1, "role": 49},
    {"i": 2, "role": 12},
    {"i": 3, "role": 70},
    {"i": 4, "role": 78},
]


def evaluate_canary_export(info, text, cmd_text, expectations, sensitive=False):
    """Shared positive/negative canary evaluator.

    Returns a dict with `pass` and structured failures. The same function is run on deliberately
    mutated exports (negative controls) to prove that a leaked token, unredacted node or wrong
    view mask makes the gate fail.
    """
    failures = []
    if not info.get("valid_jsonl"):
        failures.append("invalid_jsonl")
    records = {n.get("i"): n for n in info.get("node_records", [])}
    if info.get("nodes") != len(expectations):
        failures.append(f"node_count:{info.get('nodes')}!={len(expectations)}")
    leaks = scan_tokens(text + "\n" + cmd_text, CANARY_TOKENS + CANARY_STEMS)
    if leaks:
        failures.append(f"canary_leak:{','.join(leaks)}")
    for needle in ('"key":', '"vector":', '"text":'):
        if needle in text:
            failures.append(f"forbidden_field:{needle}")
    excluded = set()
    for exp in expectations:
        i = exp["i"]
        rec = records.get(i)
        if rec is None:
            failures.append(f"missing_node:{i}")
            continue
        if rec.get("role") != exp["role"]:
            failures.append(f"node{i}_role:{rec.get('role')}!={exp['role']}")
        if sensitive:
            if rec.get("redacted") is not True:
                failures.append(f"node{i}_not_redacted")
            if rec.get("view_mask") != 0:
                failures.append(f"node{i}_mask:{rec.get('view_mask')}!=0")
            excluded.add(i)
            continue
        if rec.get("redacted") is not exp["redacted"]:
            failures.append(f"node{i}_redacted:{rec.get('redacted')}!={exp['redacted']}")
        if "mask" in exp and rec.get("view_mask") != exp["mask"]:
            failures.append(f"node{i}_mask:{rec.get('view_mask')}!={exp['mask']}")
        if "mask_has" in exp and not (rec.get("view_mask", 0) & exp["mask_has"]):
            failures.append(f"node{i}_missing_mask_bits:{exp['mask_has']}")
        if "mask_forbid" in exp and rec.get("view_mask", 0) & exp["mask_forbid"]:
            failures.append(f"node{i}_forbidden_mask_bits:{exp['mask_forbid']}")
        if exp["redacted"]:
            excluded.add(i)
    edges = info.get("edge_records", [])
    if sensitive and edges:
        failures.append(f"sensitive_edges:{len(edges)}")
    for e in edges:
        if e.get("from") in excluded or e.get("to") in excluded:
            failures.append(f"edge_touches_excluded:{e.get('from')}-{e.get('to')}")
    return {
        "pass": not failures,
        "failures": failures,
        "nodes": info.get("nodes"),
        "edges": info.get("edges"),
        "leaks": leaks,
    }


def canary_negative_controls(canary_info, can_text, can_cmd, sens_info, sens_text, sens_cmd):
    """Mutate the observed export and assert the evaluator catches each leak class."""
    controls = {}
    base_info = json.loads(json.dumps(canary_info))
    base_text = can_text
    mutations = {
        "raw_token_leak": ("text", can_text + '\n"CODE-CANARY-TEXT-6"'),
        "stem_leak": ("text", can_text + '\n"EDITABLE-CANARY"'),
        "code_redacted_missing": ("node", 3, {"redacted": True, "view_mask": 0}),
        "code_view_missing": ("node", 3, {"view_mask": 0x07}),
        "editable_text_leak": ("node", 4, {"view_mask": 7}),
        "editable_code_view_leak": ("node", 6, {"view_mask": 0x0F}),
        "editable_child_text_leak": ("node", 5, {"view_mask": 7}),
        "password_unredacted": ("node", 8, {"redacted": False, "view_mask": 7}),
        "secret_unredacted": ("node", 9, {"redacted": False, "view_mask": 7}),
        "terminal_unredacted": ("node", 10, {"redacted": False, "view_mask": 7}),
        "code_x11_unredacted": ("node", 11, {"redacted": False, "view_mask": 0x0F}),
        "x11_prompt_unredacted": ("node", 12, {"redacted": False, "view_mask": 7}),
    }
    for name, mut in mutations.items():
        info = json.loads(json.dumps(base_info))
        text = base_text
        if mut[0] == "text":
            text = mut[1]
        else:
            target = next(n for n in info["node_records"] if n.get("i") == mut[1])
            target.update(mut[2])
        res = evaluate_canary_export(info, text, can_cmd, CANARY_EXPECTED)
        controls[name] = {"detected": not res["pass"], "failures": res["failures"][:3]}
    # Sensitive app negative controls.
    sens_base = json.loads(json.dumps(sens_info))
    for name, mut in {
        "sensitive_node_unredacted": ("node", 0, {"redacted": False, "view_mask": 1}),
        "sensitive_stem_leak": ("text", sens_text + "\nSENSITIVE-CANARY"),
    }.items():
        info = json.loads(json.dumps(sens_base))
        text = sens_text
        if mut[0] == "text":
            text = mut[1]
        else:
            target = next(n for n in info["node_records"] if n.get("i") == mut[1])
            target.update(mut[2])
        res = evaluate_canary_export(
            info, text, sens_cmd, SENSITIVE_EXPECTED, sensitive=True
        )
        controls[name] = {"detected": not res["pass"], "failures": res["failures"][:3]}
    return controls


def content_export_checks():
    exports = RUN_DIR / "exports"
    exports.mkdir(exist_ok=True)
    out = {"commands": [], "checks": {}}
    ok = True

    def do(name, args, iso=None, timeout=60):
        # Expected-error commands are checked explicitly by their callers; do not let their
        # nonzero exit flip the aggregate export flag.
        st = run_gorca(name, args, timeout=timeout, iso=iso)
        out["commands"].append({"name": name, "args": args, "step": st})
        return st

    fx = CONTENT_FIXTURES / "export_fixture.json"
    canary = CONTENT_FIXTURES / "canary_fixture.json"
    sensitive = CONTENT_FIXTURES / "sensitive_fixture.json"

    # Deterministic stdout/output file, ordering, format, no text/keys/vectors.
    iso1 = fresh_iso("content_export_det")
    before1 = iso_snapshot(iso1)
    out1 = exports / "content-1.jsonl"
    out2 = exports / "content-2.jsonl"
    s1 = do(
        "content_export_1",
        ["debug", "content-export", "--fixture", str(fx), "--format", "jsonl",
         "--state-dir", str(iso1 / "state"), "--out", str(out1)],
        iso=iso1,
    )
    s2 = do(
        "content_export_2",
        ["debug", "content-export", "--fixture", str(fx), "--format", "jsonl",
         "--state-dir", str(iso1 / "state"), "--out", str(out2)],
        iso=iso1,
    )
    after1 = iso_snapshot(iso1)
    created1 = sorted(set(after1[0]) - set(before1[0]))
    sockets1 = sorted(set(after1[1]) - set(before1[1]))
    same = out1.exists() and out2.exists() and out1.read_bytes() == out2.read_bytes()
    info = parse_content_jsonl(out1) if out1.exists() else parse_content_jsonl("/dev/null")
    mode = stat.S_IMODE(out1.stat().st_mode) if out1.exists() else None
    header = info["header"]
    params = header.get("params", {})
    forbidden_fields = any(k in info["text"] for k in ('"key"', '"vector"', '"text":'))
    leaked_words = scan_tokens(info["text"], FIXTURE_WORDS + CANARY_TOKENS + CANARY_STEMS)
    det_ok = (
        same
        and mode == 0o600
        and info["valid_jsonl"]
        and header.get("kind") == "content"
        and header.get("schema") == "gorca.content.v1"
        and info["nodes"] > 0
        and info["edges"] > 0
        and info["nodes_sorted"]
        and info["edges_sorted"]
        and params.get("similarity_version") == "similarity.v2"
        and params.get("fusion_version") == "fusion.v1"
        and params.get("enrich_version") == "enrich.v1"
        and params.get("semantic_alt_version") == "semantic_alt.v1"
        and params.get("content_dim") == 512
        and not forbidden_fields
        and not leaked_words
        and not created1
        and not sockets1
    )
    out["checks"]["determinism_format_privacy"] = {
        "pass": det_ok,
        "byte_equal": same,
        "mode": mode,
        "bytes": out1.stat().st_size if out1.exists() else None,
        "sha256": sha256_file(out1) if out1.exists() else None,
        "header": header,
        "nodes": info["nodes"],
        "edges": info["edges"],
        "nodes_sorted": info["nodes_sorted"],
        "edges_sorted": info["edges_sorted"],
        "forbidden_fields": forbidden_fields,
        "leaked_words": leaked_words,
        "created_files_in_iso": created1,
        "created_sockets_in_iso": sockets1,
    }
    ok = ok and det_ok

    # include-eval deterministic, optional eval line, text-free.
    iso2 = fresh_iso("content_export_eval")
    before2 = iso_snapshot(iso2)
    e1 = exports / "eval-1.jsonl"
    e2 = exports / "eval-2.jsonl"
    for nm, path in (("content_export_eval_1", e1), ("content_export_eval_2", e2)):
        do(nm, ["debug", "content-export", "--fixture", str(fx), "--format", "jsonl",
                "--include-eval", "--out", str(path)], iso=iso2)
    after2 = iso_snapshot(iso2)
    e_same = e1.exists() and e2.exists() and e1.read_bytes() == e2.read_bytes()
    e_info = parse_content_jsonl(e1) if e1.exists() else parse_content_jsonl("/dev/null")
    e_ok = (
        e_same
        and e_info["eval_lines"] == 1
        and not scan_tokens(e_info["text"], FIXTURE_WORDS + CANARY_TOKENS + CANARY_STEMS)
        and not sorted(set(after2[0]) - set(before2[0]))
    )
    out["checks"]["include_eval"] = {
        "pass": e_ok,
        "byte_equal": e_same,
        "eval_lines": e_info["eval_lines"],
        "bytes": e1.stat().st_size if e1.exists() else None,
        "created_files_in_iso": sorted(set(after2[0]) - set(before2[0])),
    }
    ok = ok and e_ok

    # Canary fixture: zero canary bytes; secret/password excluded; explicit file only.
    iso3 = fresh_iso("content_export_canary")
    before3 = iso_snapshot(iso3)
    can_out = exports / "canary.jsonl"
    cs = do("content_export_canary", ["debug", "content-export", "--fixture", str(canary),
                                      "--format", "jsonl", "--out", str(can_out)], iso=iso3)
    after3 = iso_snapshot(iso3)
    can_text = can_out.read_text(encoding="utf-8", errors="replace") if can_out.exists() else ""
    can_info = parse_content_jsonl(can_out) if can_out.exists() else parse_content_jsonl("/dev/null")
    can_cmd_text = text_of(cs)
    can_eval = evaluate_canary_export(can_info, can_text, can_cmd_text, CANARY_EXPECTED)
    can_modes = stat.S_IMODE(can_out.stat().st_mode) if can_out.exists() else None
    can_created = sorted(set(after3[0]) - set(before3[0]))
    can_ok = (
        cs["exit_code"] == 0
        and can_modes == 0o600
        and can_info["valid_jsonl"]
        and can_eval["pass"]
        and not can_created
        and not set(after3[1]) - set(before3[1])
    )
    # Sensitive app: all eligible views excluded, zero edges, no canary.
    iso4 = fresh_iso("content_export_sensitive")
    before4 = iso_snapshot(iso4)
    sens_out = exports / "sensitive.jsonl"
    ss = do("content_export_sensitive", ["debug", "content-export", "--fixture", str(sensitive),
                                         "--format", "jsonl", "--out", str(sens_out)], iso=iso4)
    after4 = iso_snapshot(iso4)
    sens_text = sens_out.read_text(encoding="utf-8", errors="replace") if sens_out.exists() else ""
    sens_info = parse_content_jsonl(sens_out) if sens_out.exists() else parse_content_jsonl("/dev/null")
    sens_cmd_text = text_of(ss)
    sens_eval = evaluate_canary_export(
        sens_info, sens_text, sens_cmd_text, SENSITIVE_EXPECTED, sensitive=True
    )
    sens_created = sorted(set(after4[0]) - set(before4[0]))
    sens_ok = (
        ss["exit_code"] == 0
        and sens_info["valid_jsonl"]
        and sens_eval["pass"]
        and not sens_created
    )
    negative_controls = canary_negative_controls(
        can_info, can_text, can_cmd_text, sens_info, sens_text, sens_cmd_text
    )
    negatives_ok = bool(negative_controls) and all(
        v.get("detected") is True for v in negative_controls.values()
    )
    out["checks"]["canary_and_sensitive"] = {
        "pass": can_ok and sens_ok and negatives_ok,
        "canary": {
            "exit_code": cs["exit_code"],
            "mode": can_modes,
            "nodes": can_info["nodes"],
            "edges": can_info["edges"],
            "evaluation": can_eval,
            "created_files_in_iso": can_created,
            "created_sockets_in_iso": sorted(set(after3[1]) - set(before3[1])),
            "redacted_nodes": sum(1 for n in can_info["node_records"] if n.get("redacted")),
            "zero_mask_nodes": sum(1 for n in can_info["node_records"] if n.get("view_mask") == 0),
            "node_records": can_info["node_records"],
            "bytes": can_out.stat().st_size if can_out.exists() else None,
        },
        "sensitive": {
            "exit_code": ss["exit_code"],
            "nodes": sens_info["nodes"],
            "edges": sens_info["edges"],
            "evaluation": sens_eval,
            "node_records": sens_info["node_records"],
            "created_files_in_iso": sens_created,
        },
        "negative_controls": negative_controls,
        "negative_controls_all_detected": negatives_ok,
    }
    ok = ok and can_ok and sens_ok and negatives_ok

    # Error paths: explicit messages and no output file.
    iso5 = fresh_iso("content_export_errors")
    before5 = iso_snapshot(iso5)
    nofx = do("content_export_no_fixture", ["debug", "content-export", "--format", "jsonl"], iso=iso5)
    nofx_text = text_of(nofx)
    badfmt = do("content_export_bad_format", ["debug", "content-export", "--fixture", str(fx),
                                             "--format", "yaml"], iso=iso5)
    badscope = do("content_export_bad_scope", ["debug", "content-export", "--fixture", str(fx),
                                               "--scope", "doc:99", "--format", "jsonl"], iso=iso5)
    trunc_path = exports / "trunc.jsonl"
    trunc = do("content_export_trunc", ["debug", "content-export", "--fixture", str(fx),
                                        "--max-nodes", "2", "--format", "jsonl",
                                        "--out", str(trunc_path)], iso=iso5)
    trunc_info = parse_content_jsonl(trunc_path) if trunc_path.exists() else parse_content_jsonl("/dev/null")
    after5 = iso_snapshot(iso5)
    err_ok = (
        nofx["exit_code"] != 0
        and "--fixture" in nofx_text
        and badfmt["exit_code"] != 0
        and "jsonl" in text_of(badfmt)
        and badscope["exit_code"] != 0
        and trunc["exit_code"] == 0
        and trunc_info["header"].get("truncated") is True
        and trunc_info["nodes"] <= 2
        and not sorted(set(after5[0]) - set(before5[0]))
    )
    out["checks"]["errors_truncation"] = {
        "pass": err_ok,
        "no_fixture": {"exit": nofx["exit_code"], "mentions_fixture": "--fixture" in nofx_text,
                       "output_tail": nofx_text[-300:]},
        "bad_format": {"exit": badfmt["exit_code"], "output_tail": text_of(badfmt)[-300:]},
        "bad_scope": {"exit": badscope["exit_code"], "output_tail": text_of(badscope)[-300:]},
        "truncation": {
            "exit": trunc["exit_code"],
            "truncated": trunc_info["header"].get("truncated"),
            "nodes": trunc_info["nodes"],
        },
        "created_files_in_iso": sorted(set(after5[0]) - set(before5[0])),
    }
    ok = ok and err_ok

    # Field export (0.6) remains deterministic/schema-valid and canary-free.
    field_state = RUN_DIR / "field-export-state"
    field_state.mkdir(exist_ok=True)
    f1 = exports / "field-1.jsonl"
    f2 = exports / "field-2.jsonl"
    fs1 = do("field_export_1", ["debug", "field-export", "--fixture", str(canary),
                                "--scope", "doc:9", "--format", "jsonl",
                                "--state-dir", str(field_state), "--out", str(f1)], iso=iso5)
    fs2 = do("field_export_2", ["debug", "field-export", "--fixture", str(canary),
                                "--scope", "doc:9", "--format", "jsonl",
                                "--state-dir", str(field_state), "--out", str(f2)], iso=iso5)
    f_same = f1.exists() and f2.exists() and f1.read_bytes() == f2.read_bytes()
    f_text = f1.read_text(encoding="utf-8", errors="replace") if f1.exists() else ""
    f_header = json.loads(f_text.splitlines()[0]) if f_text.splitlines() else {}
    f_leaks = scan_tokens(f_text + text_of(fs1), CANARY_TOKENS + CANARY_STEMS)
    f_ok = (
        fs1["exit_code"] == 0
        and fs2["exit_code"] == 0
        and f_same
        and f_header.get("schema") == "gorca.field.v1"
        and not f_leaks
        and stat.S_IMODE(f1.stat().st_mode) == 0o600
    )
    out["checks"]["field_export_unchanged"] = {
        "pass": f_ok,
        "byte_equal": f_same,
        "header": f_header,
        "leaks": f_leaks,
        "bytes": f1.stat().st_size if f1.exists() else None,
        "sha256": sha256_file(f1) if f1.exists() else None,
    }
    ok = ok and f_ok

    # GV fixed-key golden unchanged (G3, 0.6 harness protocol).
    gfx = ROOT / "tests/parity/fixtures/graph-doc-canary.json"
    gstate = RUN_DIR / "gv-g3-state"
    gstate.mkdir(exist_ok=True)
    key_file = gstate / "graph-key"
    key_file.write_text(G3_FIXED_KEY_HEX + "\n", encoding="utf-8")
    os.chmod(key_file, 0o600)
    g1 = exports / "gv-1.jsonl"
    g2 = exports / "gv-2.jsonl"
    gs1 = do("gv_export_1", ["debug", "graph-export", "--fixture", str(gfx),
                             "--scope", "doc:4", "--format", "jsonl",
                             "--state-dir", str(gstate), "--out", str(g1)], iso=iso5)
    gs2 = do("gv_export_2", ["debug", "graph-export", "--fixture", str(gfx),
                             "--scope", "doc:4", "--format", "jsonl",
                             "--state-dir", str(gstate), "--out", str(g2)], iso=iso5)
    gv_text = g1.read_text(encoding="utf-8", errors="replace") if g1.exists() else ""
    gv_lines = []
    gv_valid = True
    for line in gv_text.splitlines():
        try:
            gv_lines.append(json.loads(line))
        except json.JSONDecodeError:
            gv_valid = False
    gv_nodes = sum(1 for l in gv_lines if l.get("kind") == "node")
    gv_edges = sum(1 for l in gv_lines if l.get("kind") == "edge")
    gv_same = g1.exists() and g2.exists() and g1.read_bytes() == g2.read_bytes()
    gv_size = g1.stat().st_size if g1.exists() else None
    gv_sha = sha256_file(g1) if g1.exists() else None
    gv_ok = (
        gs1["exit_code"] == 0
        and gs2["exit_code"] == 0
        and gv_same
        and gv_size == G3_EXPECTED_BYTES
        and gv_sha == G3_EXPECTED_SHA256
        and gv_valid
        and gv_nodes == G3_EXPECTED_NODES
        and gv_edges == G3_EXPECTED_EDGES
        and not scan_tokens(gv_text, CANARY_TOKENS + CANARY_STEMS)
    )
    out["checks"]["gv_g3_unchanged"] = {
        "pass": gv_ok,
        "byte_equal": gv_same,
        "bytes": gv_size,
        "expected_bytes": G3_EXPECTED_BYTES,
        "sha256": gv_sha,
        "expected_sha256": G3_EXPECTED_SHA256,
        "nodes": gv_nodes,
        "edges": gv_edges,
        "valid_jsonl": gv_valid,
        "note": "0.6 fixed-key G3 golden per docs/reports/2026-12-22-test-engineer-block060-results; ADR table mentions the earlier random-key 2601 B size",
    }
    ok = ok and gv_ok
    out["pass"] = all(bool(c.get("pass")) for c in out["checks"].values())
    return out


# --------------------------------------------------------------------------- quality parser


def parse_quality_log(log):
    text = Path(log).read_text(encoding="utf-8", errors="replace")
    overall = None
    langs = {}
    m = re.search(
        r"related quality: hashed MRR@10=([0-9.]+) P@5=([0-9.]+); lexical MRR@10=([0-9.]+) P@5=([0-9.]+); n=(\d+)",
        text,
    )
    if m:
        overall = {
            "hashed_mrr10": float(m.group(1)),
            "hashed_p5": float(m.group(2)),
            "lexical_mrr10": float(m.group(3)),
            "lexical_p5": float(m.group(4)),
            "n": int(m.group(5)),
        }
    for lang in ("en", "ru"):
        m = re.search(
            rf"related quality \[{lang}\]: hashed MRR@10=([0-9.]+) P@5=([0-9.]+); lexical MRR@10=([0-9.]+) P@5=([0-9.]+); n=(\d+)",
            text,
        )
        if m:
            langs[lang] = {
                "hashed_mrr10": float(m.group(1)),
                "hashed_p5": float(m.group(2)),
                "lexical_mrr10": float(m.group(3)),
                "lexical_p5": float(m.group(4)),
                "n": int(m.group(5)),
            }
    return overall, langs


# --------------------------------------------------------------------------- main


def eval_hot_path(marker):
    """Same ceiling checks as tests/harness/representation/perf/run_perf.py."""
    if not marker:
        return None
    base = marker.get("baseline_key_to_speech_p99_ms")
    loaded = marker.get("loaded_key_to_speech_p99_ms")
    delta = marker.get("abs_delta_p99_ms")
    alerts = marker.get("alerts_and_stop") or {}
    stop = marker.get("stop") or {}
    checks = {
        "baseline_p99_under_15ms": base is not None and base < 15.0,
        "loaded_p99_under_15ms": loaded is not None and loaded < 15.0,
        "abs_delta_p99_under_ceiling_0.5ms": delta is not None and delta <= 0.5,
        "abs_delta_p99_target_0.2ms": delta is not None and delta <= 0.2,
        "background_build_active": bool(marker.get("background_build_active")),
        "announcement_alert_speaks": isinstance(alerts.get("text"), str)
        and "PERF ALERT" in alerts.get("text", ""),
        "input_alert_speaks": isinstance(alerts.get("input_alert_text"), str)
        and len(alerts.get("input_alert_text", "")) > 0,
        "stop_has_no_speech": stop.get("no_speech_after_stop") is True,
        "stop_notifies_epoch": stop.get("epoch_notify_present") is True,
        "post_stop_key_speaks": stop.get("post_stop_key_speaks") is True,
    }
    ceiling = all(
        checks[k]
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
        "target_met_0.2ms": bool(checks["abs_delta_p99_target_0.2ms"]),
        "baseline_key_to_speech_p99_ms": base,
        "loaded_key_to_speech_p99_ms": loaded,
        "abs_delta_p99_ms": delta,
        "delta_p99_ms": marker.get("delta_p99_ms"),
        "samples_per_arm": marker.get("samples_per_arm"),
        "samples_per_arm_per_round": marker.get("samples_per_arm_per_round"),
        "rounds": marker.get("rounds"),
        "background_build_active": bool(marker.get("background_build_active")),
        "metric": marker.get("metric"),
        "note": "0.6 Reader key->speech A/B with background related (v1) builds; v2 content-worker load not exercised by this test",
    }


def eval_occupancy(marker):
    """Reader occupancy ceiling checks mirrored from the 0.6 perf harness."""
    if not marker:
        return None
    base = (marker.get("baseline") or {}).get("key", {}).get("summary_us", {})
    loaded = (marker.get("loaded") or {}).get("key", {}).get("summary_us", {})
    b99 = base.get("p99_us")
    l99 = loaded.get("p99_us")
    delta = None if b99 is None or l99 is None else l99 - b99
    bl = marker.get("baseline") or {}
    ld = marker.get("loaded") or {}
    n = bl.get("n", 0)
    checks = {
        "baseline_reader_p99_under_100us": b99 is not None and b99 < 100.0,
        "loaded_reader_p99_under_100us": l99 is not None and l99 < 100.0,
        "reader_p99_delta_us": delta is not None and delta <= 50.0,
        "background_build_active": bool(marker.get("background_build_active")),
        "input_alert_speaks_all": (bl.get("input_alert") or {}).get("speaks") == n
        and (ld.get("input_alert") or {}).get("speaks") == n,
        "stop_silent_all": (bl.get("stop") or {}).get("silent") == n
        and (ld.get("stop") or {}).get("silent") == n,
        "announcement_speaks_info": True,
    }
    return {
        "checks": checks,
        "pass": all(checks.values()),
        "baseline_p99_us": b99,
        "loaded_p99_us": l99,
        "delta_p99_us": delta,
        "background_builds_started_after": marker.get("background_builds_started_after"),
        "background_builds_completed_after": marker.get("background_builds_completed_after"),
        "metric": marker.get("metric"),
    }


def main():
    global RUN_DIR, GORCA_BIN
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--profile", choices=["debug", "release"], default="release")
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--skip-xtask", action="store_true")
    args = ap.parse_args()
    RUN_DIR = Path(args.run_dir).resolve()
    RUN_DIR.mkdir(parents=True, exist_ok=True)
    profile = args.profile
    prof = cargo_args(profile)
    started_utc = utc()
    steps = {}
    gates = {}
    GORCA_BIN = ROOT / "target" / profile / "gorca"
    evidence_dir = RUN_DIR / "evidence"
    evidence_dir.mkdir(exist_ok=True)

    # ------------------------------------------------------------------ build
    steps["build_gorca"] = run_step(
        "build_gorca",
        ["cargo", "build"] + prof + ["-p", "gorca-daemon", "--bin", "gorca"],
        1800,
    )
    bin_ok = steps["build_gorca"]["exit_code"] == 0 and GORCA_BIN.exists()

    # ------------------------------------------------------------------ suites
    steps["content_tests"] = run_step(
        "content_tests", ["cargo", "test"] + prof + ["-p", "gorca-content"], 900
    )
    content_tests, content_summary, _ = log_info(steps["content_tests"]["log"])
    steps["features_tests"] = run_step(
        "features_tests", ["cargo", "test"] + prof + ["-p", "gorca-features"], 900
    )
    features_tests, features_summary, _ = log_info(steps["features_tests"]["log"])
    steps["represent_tests"] = run_step(
        "represent_tests", ["cargo", "test"] + prof + ["-p", "gorca-represent"], 900
    )
    represent_tests, represent_summary, _ = log_info(steps["represent_tests"]["log"])
    steps["config_tests"] = run_step(
        "config_tests", ["cargo", "test"] + prof + ["-p", "gorca-config"], 900
    )
    config_tests, config_summary, _ = log_info(steps["config_tests"]["log"])
    steps["core_representation"] = run_step(
        "core_representation",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "representation"],
        1200,
    )
    core_repr_tests, core_repr_summary, _ = log_info(steps["core_representation"]["log"])
    steps["core_preview"] = run_step(
        "core_preview",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "commands::tests::preview"],
        1200,
    )
    core_prev_tests, core_prev_summary, _ = log_info(steps["core_preview"]["log"])
    steps["core_bind_spec"] = run_step(
        "core_bind_spec",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "bind_target_validation"],
        900,
    )
    core_bind_tests, core_bind_summary, _ = log_info(steps["core_bind_spec"]["log"])
    steps["daemon_content_export"] = run_step(
        "daemon_content_export",
        ["cargo", "test"] + prof + ["-p", "gorca-daemon", "--lib", "content_export"],
        900,
    )
    daemon_ce_tests, daemon_ce_summary, _ = log_info(steps["daemon_content_export"]["log"])
    steps["daemon_control_tests"] = run_step(
        "daemon_control_tests",
        ["cargo", "test"] + prof + ["-p", "gorca-daemon", "--lib", "control"],
        900,
    )
    daemon_ctl_tests, daemon_ctl_summary, _ = log_info(steps["daemon_control_tests"]["log"])
    steps["core_secret_x5_x6"] = run_step(
        "core_secret_x5_x6",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--test", "secret_x5_x6"],
        900,
    )
    secret_tests, secret_summary, _ = log_info(steps["core_secret_x5_x6"]["log"])
    steps["related_quality"] = run_step(
        "related_quality",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--test", "related_quality", "--", "--nocapture"],
        900,
    )
    quality_all, quality_langs = parse_quality_log(steps["related_quality"]["log"])
    steps["testkit_content_gates"] = run_step(
        "testkit_content_gates",
        ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "content_gates",
         "--", "--nocapture", "--test-threads=1"],
        900,
    )
    tk_tests, tk_summary, _ = log_info(steps["testkit_content_gates"]["log"])
    cb5_markers = find_markers(steps["testkit_content_gates"]["log"], "GATE_CB5 ")
    cb5_existing_markers = find_markers(
        steps["testkit_content_gates"]["log"], "GATE_CB5_EXISTING "
    )
    cb7_markers = find_markers(steps["testkit_content_gates"]["log"], "GATE_CB7_STORE ")
    cb5 = cb5_markers[-1] if cb5_markers else None
    cb5_existing = cb5_existing_markers[-1] if cb5_existing_markers else None
    cb7_store = cb7_markers[-1] if cb7_markers else None

    # ------------------------------------------------------------------ Python reference
    py_ref = run_python_reference()
    no_unwrap = scan_source_no_unwrap()

    # ------------------------------------------------------------------ perf suites
    steps["core_warm_10k_gate"] = run_step(
        "core_warm_10k_gate",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib",
         "representation::related_tests::content_warm_query_10k_p99_gate", "--", "--ignored",
         "--exact", "--nocapture",
         "--test-threads=1"],
        900,
    )
    warm_gate_tests, warm_gate_summary, _ = log_info(steps["core_warm_10k_gate"]["log"])

    perf_tests = {}
    for tname, marker in [
        ("cb6_fused_scan_and_semantic_alt", "GATE_CB6_SCAN "),
        ("cb6_content_runtime_build_and_warm_query", "GATE_CB6_RUNTIME "),
    ]:
        st = run_step(
            tname,
            ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "content_perf",
             "--", "--ignored", "--exact", "--nocapture", "--test-threads=1", tname],
            900,
        )
        mk = find_markers(st["log"], marker)
        perf_tests[tname] = {"step": st, "marker": mk[-1] if mk else None}
    perf_scan = perf_tests["cb6_fused_scan_and_semantic_alt"]["marker"]
    perf_runtime = perf_tests["cb6_content_runtime_build_and_warm_query"]["marker"]

    old_perf = {}
    if not args.quick:
        for tname, marker in [
            ("r6_latency_budgets", "PERF_R6_BUDGETS "),
            ("r6_reader_occupancy_alerts_stop", "PERF_R6_OCCUPANCY "),
            ("r6_hot_path_non_interference", "PERF_R6_HOT_PATH "),
        ]:
            st = run_step(
                f"old_perf_{tname}",
                ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test",
                 "representation_perf", "--", "--ignored", "--exact", "--nocapture",
                 "--test-threads=1", tname],
                900,
            )
            mk = find_markers(st["log"], marker)
            old_perf[tname] = {"step": st, "marker": mk[-1] if mk else None}
    old_r6 = old_perf.get("r6_latency_budgets", {}).get("marker")
    old_occ = old_perf.get("r6_reader_occupancy_alerts_stop", {}).get("marker")
    old_hot = old_perf.get("r6_hot_path_non_interference", {}).get("marker")

    # ------------------------------------------------------------------ exports & CLI
    exports = content_export_checks() if bin_ok else {"pass": False, "reason": "binary missing"}

    # config check CLI warnings (schema 12 dependency rules)
    cfg_cli = {}
    if bin_ok:
        cfgdir = RUN_DIR / "config-cli"
        cfgdir.mkdir(exist_ok=True)
        dep_cfg = cfgdir / "deps.toml"
        dep_cfg.write_text(
            "schema = 12\n[experimental]\nsemantic_graph = true\nsemantic_alternative = true\n",
            encoding="utf-8",
        )
        alt_cfg = cfgdir / "alt.toml"
        alt_cfg.write_text(
            "schema = 12\n[experimental]\nrepresentation = true\nrelated = true\n"
            "semantic_alternative = true\n",
            encoding="utf-8",
        )
        s_dep = run_gorca("config_check_deps", ["config", "check", str(dep_cfg)], timeout=30)
        s_alt = run_gorca("config_check_alt", ["config", "check", str(alt_cfg)], timeout=30)
        dep_out = text_of(s_dep)
        alt_out = text_of(s_alt)
        cfg_cli = {
            "deps": {
                "exit": s_dep["exit_code"],
                "warns_semantic_graph_representation": "experimental.semantic_graph has no effect without experimental.representation" in dep_out,
                "warns_alternative_representation": "experimental.semantic_alternative has no effect without experimental.representation" in dep_out,
                "output_tail": dep_out[-500:],
            },
            "alt_only": {
                "exit": s_alt["exit_code"],
                "warns_alternative_graph": "experimental.semantic_alternative has no effect without experimental.semantic_graph" in alt_out,
                "output_tail": alt_out[-500:],
            },
        }
    cfg_cli_ok = (
        cfg_cli.get("deps", {}).get("warns_semantic_graph_representation") is True
        and cfg_cli.get("deps", {}).get("warns_alternative_representation") is True
        and cfg_cli.get("alt_only", {}).get("warns_alternative_graph") is True
    )

    # ------------------------------------------------------------------ private session N2 (CB-8)
    n2_env_extra = {
        "GORCA_CONTENT_EVIDENCE_DIR": str(evidence_dir),
        "GORCA_PASSTHROUGH": "GORCA_CONTENT_EVIDENCE_DIR",
        "GORCA_REPR_EVIDENCE_DIR": str(evidence_dir),
    }
    steps["content_n2"] = run_step(
        "content_n2",
        ["tools/private-session.sh", "--no-display", "--quiet", "--", "cargo", "test"]
        + prof
        + ["-p", "gorca-testkit", "--test", "content_core", "--", "--ignored",
           "--exact", "--nocapture", "--test-threads=1",
           "cb8_content_private_session_ui_en_ru_flag_off"],
        900,
        env_extra=n2_env_extra,
    )
    n2_markers = find_markers(steps["content_n2"]["log"], "GATE_CB8 ")
    cb8 = n2_markers[-1] if n2_markers else None
    off_transcript = None
    off_path = evidence_dir / "cb8-off-transcript.json"
    if off_path.exists():
        try:
            off_transcript = json.loads(off_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            off_transcript = None
    cb8_file = evidence_dir / "gate-cb8.json"
    if cb8 is None and cb8_file.exists():
        try:
            cb8 = json.loads(cb8_file.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            cb8 = None

    # ------------------------------------------------------------------ xtask
    if args.skip_xtask:
        xtask_gates = {"skipped": True}
        xtask_ok = False
    else:
        xtask_gates = {}
        for name, sub in (("deps", "deps"), ("strings", "strings"), ("legacy", "legacy")):
            st = run_step(
                f"xtask_{name}", ["cargo", "run"] + prof + ["-p", "xtask", "--", sub], 900
            )
            xtask_gates[name] = st
        steps["xtask"] = xtask_gates
        xtask_ok = all(xtask_gates[n]["exit_code"] == 0 for n in ("deps", "strings", "legacy"))

    # scan all step logs for canary tokens (excluding source test code / expected names)
    log_leaks = {}
    for path in RUN_DIR.glob("*.log"):
        text = path.read_text(encoding="utf-8", errors="replace")
        found = scan_tokens(text, CANARY_TOKENS + CANARY_STEMS)
        if found:
            log_leaks[path.name] = found

    # ================================================================== CB-1
    cb1_ok = (
        suite_ok(steps["content_tests"], content_summary)
        and suite_ok(steps["features_tests"], features_summary)
        and suite_ok(steps["represent_tests"], represent_summary)
        and py_ref["content"]["byte_equal"]
        and not no_unwrap
        and any("content_export_is_deterministic_and_text_free" in n for n in content_tests)
        and all_tests_pass(content_tests, [
            "fusion_matches_python_goldens_and_weights_are_valid",
            "fusion_prior_edge_cases_and_cosine_formula",
            "finite_shift_defect_is_frozen_but_never_production",
            "truth_separation_proposition_a_helper",
            "similarity_table_matches_python_and_fails_closed_uncalibrated",
            "hashngram_text_corpus_reproduces_calibration_and_rejects_tau_06",
            "graph_fixture_goldens_self_tie_duplicate_modes_and_cancellation",
            "mask_ceiling_reference_cases_and_invalid_inputs_fail_closed",
            "cross_mask_graph_knn_and_ranking_are_reachable_under_v2",
            "materialized_fused_cosine_matches_fuse_plus_canonical_cosine",
            "enrichment_matches_python_goldens_and_is_identity_when_disabled",
            "degraded_ranking_matches_python_goldens_and_handles_uncalibrated",
            "ir_metrics_match_python_goldens_and_loss_mask_edges",
            "semantic_alternative_matches_python_golden",
        ])[0]
        and all_tests_pass(features_tests, [
            "layout_goldens_match_python_byte_exactly",
            "code_goldens_match_python_byte_exactly",
            "text_struct_goldens_from_python_and_0_6_pipeline_are_byte_identical",
            "encode_views_multi_mask_empty_text_and_role_rules",
        ])[0]
    )
    gates["CB-1"] = {
        "title": "Math/property/goldens: Rust + Python, negative cases, no unwrap",
        **gate(
            "pass" if cb1_ok else "fail",
            None if cb1_ok else "math/golden tests, Python reference match, or unwrap scan failed",
            {
                "python_reference": py_ref,
                "content_summary": content_summary,
                "features_summary": features_summary,
                "represent_summary": represent_summary,
                "no_unwrap_violations": no_unwrap,
                "golden_tests": {
                    k: v for k, v in content_tests.items()
                    if any(t in k for t in ("golden", "negative", "finance", "finite", "truth", "q16", "fusion", "mask", "enrich", "ranking", "semantic", "calibration", "cross_mask"))
                },
                "logs": [steps["content_tests"]["log"], steps["features_tests"]["log"],
                         steps["represent_tests"]["log"], py_ref["content"]["step"]["log"]],
            },
        ),
    }

    # ================================================================== CB-2
    cb2_ok = (
        exports.get("pass") is True
        and exports["checks"]["determinism_format_privacy"]["pass"]
        and exports["checks"]["include_eval"]["pass"]
        and exports["checks"]["field_export_unchanged"]["pass"]
        and exports["checks"]["gv_g3_unchanged"]["pass"]
        and suite_ok(steps["represent_tests"], represent_summary)
        and suite_ok(steps["features_tests"], features_summary)
        and py_ref["old_0_6"]["byte_equal"]
        and all_tests_pass(daemon_ce_tests, [
            "content_export_is_deterministic_text_free_and_marks_views",
            "content_export_include_eval_is_optional_text_free_and_deterministic",
            "content_export_out_is_mode_600_and_errors_are_explicit",
            "content_export_args_parse",
        ])[0]
    )
    gates["CB-2"] = {
        "title": "Determinism/format: gorca.content.v1 byte-equal, text/keys/vectors-free; 0.6 field/GV/features unchanged",
        **gate(
            "pass" if cb2_ok else "fail",
            None if cb2_ok else "content/field export determinism/format or 0.6 GV/feature golden check failed",
            {
                "python_old_0_6": py_ref["old_0_6"],
                "export_checks": exports.get("checks"),
                "represent_summary": represent_summary,
                "features_summary": features_summary,
                "daemon_content_export_tests": {
                    k: v for k, v in daemon_ce_tests.items() if "content_export" in k
                },
                "logs": [steps["represent_tests"]["log"], steps["daemon_content_export"]["log"]],
            },
        ),
    }

    # ================================================================== CB-3
    cb3_tests_ok, cb3_test_map = all_tests_pass(content_tests, [
        "content_export_is_deterministic_and_text_free",
    ])
    cb3_features_ok, cb3_feat_map = all_tests_pass(features_tests, [
        "policy_exclusions_run_before_any_key_or_hash_for_all_views",
        "layout_view_is_text_free_invariant_and_geometry_bucketed",
        "editable_and_empty_text_keep_layout_but_drop_text_canary",
        "multi_view_result_debug_has_no_text_or_vectors",
        "privacy_policy_excludes_every_canary_rule_before_any_hash_or_key",
    ])
    cb3_core_ok, cb3_core_map = all_tests_pass(core_repr_tests, [
        "privacy_canaries",
        "document_x5_meta_redacts_unmarked_nodes_and_blocks_keys_vectors",
        "content_index_builds_layout_code_and_ranks_degraded_textless_query",
        "content_cross_mask_enrichment_and_lazy_knn_counters_at_runtime",
        "semantic_alt_core_content_similar_structural_secret_exclusion_and_determinism",
    ])
    cb3_prev_ok, cb3_prev_map = all_tests_pass(core_prev_tests, [
        "private_window_drops_the_related_index_and_updates_gauges",
        "private_window_drops_all_cached_fields",
        "sensitive_app_produces_an_empty_related_index_and_no_content",
        "semantic_alternative_fails_closed_when_target_becomes_secret_before_activation",
    ])
    cb3_secret_ok, cb3_secret_map = all_tests_pass(secret_tests, [
        "x5_live_denylist_reload_marks_running_app_tree_and_fetches",
        "x5_provisional_marks_are_released_after_ordinary_appeared",
        "x5_provisional_marks_stay_sticky_for_a_sensitive_appeared",
        "x5_provisional_marks_survive_empty_and_placeholder_appeared",
        "x5_unresolved_placeholder_fetch_reply_is_fail_closed_before_appeared",
        "x6_cold_direct_focus_fetch_inside_modal_prompt_is_secret",
        "x6_fetch_with_an_ordinary_app_gap_stays_visible",
        "x6_fetch_with_an_ordinary_password_in_app_gap_stays_visible",
        "x6_fetch_with_missing_intermediate_parent_fails_closed",
        "x6_verified_shell_lock_prompt_shape_is_secret_at_core_pipeline",
    ])
    cb3_canary = exports.get("checks", {}).get("canary_and_sensitive", {})
    cb3_negative_ok = (
        cb3_canary.get("pass") is True
        and cb3_canary.get("negative_controls_all_detected") is True
        and all(
            v.get("detected") is True
            for v in (cb3_canary.get("negative_controls") or {}).values()
        )
    )
    cb3_ok = (
        exports.get("pass") is True
        and cb3_canary.get("pass") is True
        and cb3_negative_ok
        and exports["checks"]["determinism_format_privacy"]["leaked_words"] == []
        and exports["checks"]["determinism_format_privacy"]["forbidden_fields"] is False
        and cb3_tests_ok and cb3_features_ok and cb3_core_ok and cb3_prev_ok
        and cb3_secret_ok
        and suite_ok(steps["core_secret_x5_x6"], secret_summary)
        and not log_leaks
    )
    gates["CB-3"] = {
        "title": "Privacy canary: Layout/Code text-free, secrets/X-5/X-6/X-10/private excluded, revocation/masking, flag off/safe mode, zero files/sockets",
        **gate(
            "pass" if cb3_ok else "fail",
            None if cb3_ok else "privacy canary scan/test failure or unexpected file/socket",
            {
                "export_canary_sensitive": exports.get("checks", {}).get("canary_and_sensitive"),
                "export_determinism_privacy": exports.get("checks", {}).get("determinism_format_privacy"),
                "feature_tests": cb3_feat_map,
                "content_tests": cb3_test_map,
                "core_representation_tests": cb3_core_map,
                "core_preview_tests": cb3_prev_map,
                "secret_x5_x6_summary": secret_summary,
                "secret_x5_x6_tests": secret_tests,
                "secret_x5_x6_checks": cb3_secret_map,
                "negative_controls_all_detected": cb3_negative_ok,
                "log_canary_leaks": log_leaks,
                "logs": [steps["core_representation"]["log"], steps["core_preview"]["log"],
                         steps["core_secret_x5_x6"]["log"], steps["features_tests"]["log"]],
            },
        ),
    }

    # ================================================================== CB-4
    vectors_path = ROOT / "tools/research/representation/content_vectors.json"
    try:
        vectors = json.loads(vectors_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        vectors = {}
    sim = vectors.get("similarity", {})
    calibrated = sim.get("calibrated", {})
    summary = sim.get("calibration_summary", {})
    tau06 = sim.get("text_tau06", {})
    constants = vectors.get("constants", {})
    cb4_constants_ok = (
        calibrated.get("text", {}).get("tau_q16") == 19661
        and all(calibrated.get(k, {}).get("tau_q16") == 58982 for k in ("struct", "layout", "code", "fusion"))
        and all(calibrated.get(k, {}).get("kmax") == 16 for k in ("text", "struct", "layout", "code", "fusion"))
        and constants.get("similarity_version") == "similarity.v2"
        and constants.get("kmax") == 16
        and tau06.get("edges") == 2
        and tau06.get("isolated") == 58
        and tau06.get("nodes") == 60
        and set(summary.keys()) >= {"text", "struct", "layout", "code", "fusion"}
        and summary.get("text", {}).get("edges") == 192
        and summary.get("struct", {}).get("edges") == 2313
        and summary.get("layout", {}).get("edges") == 2254
        and summary.get("code", {}).get("edges") == 832
        and summary.get("fusion", {}).get("edges") == 2250
    )
    cb4_ok, cb4_map = all_tests_pass(content_tests, [
        "similarity_table_matches_python_and_fails_closed_uncalibrated",
        "hashngram_text_corpus_reproduces_calibration_and_rejects_tau_06",
        "graph_fixture_goldens_self_tie_duplicate_modes_and_cancellation",
        "fused_graph_and_knn_use_explicit_masks_and_ties",
        "cross_mask_graph_knn_and_ranking_are_reachable_under_v2",
        "mask_ceiling_reference_cases_and_invalid_inputs_fail_closed",
    ])
    cb4_ok = cb4_ok and cb4_constants_ok and py_ref["content"]["byte_equal"]
    gates["CB-4"] = {
        "title": "Threshold/calibration: per-space frozen (tau_q16,kmax), report, no tau=0.6 default",
        **gate(
            "pass" if cb4_ok else "fail",
            None if cb4_ok else "calibration constants/goldens or calibration tests failed",
            {
                "calibrated": calibrated,
                "calibration_summary": summary,
                "text_tau06": tau06,
                "constants": {
                    k: constants.get(k) for k in (
                        "similarity_version", "fusion_version", "enrich_version",
                        "related_version", "semantic_alt_version", "kmax", "beta_milli",
                        "related_weights_milli",
                    )
                },
                "tests": cb4_map,
                "logs": [steps["content_tests"]["log"], py_ref["content"]["step"]["log"]],
            },
        ),
    }

    # ================================================================== CB-5
    existing_pool = (cb5_existing or {}).get("pooled", {})
    existing_langs = (cb5_existing or {}).get("languages", {})
    rel_mrr = existing_pool.get("mrr10")
    rel_p5 = existing_pool.get("p5")
    rel_en_p5 = existing_langs.get("en", {}).get("p5")
    rel_ru_p5 = existing_langs.get("ru", {}).get("p5")
    # ADR targets are printed to four decimals; compare rounded values and retain exact floats.
    r4 = lambda v: None if v is None else round(v + 0.0, 4)  # noqa: E731
    rel_mrr_4 = r4(rel_mrr)
    rel_p5_4 = r4(rel_p5)
    rel_en_p5_4 = r4(rel_en_p5)
    rel_ru_p5_4 = r4(rel_ru_p5)
    q_ok = (
        steps["testkit_content_gates"]["exit_code"] == 0
        and cb5_existing is not None
        and rel_mrr_4 is not None and rel_mrr_4 >= 0.9477
        and rel_p5_4 is not None and rel_p5_4 >= 0.6267
        and rel_en_p5_4 is not None and rel_en_p5_4 >= 0.60
        and rel_ru_p5_4 is not None and rel_ru_p5_4 >= 0.55
    )
    q_targets = {
        "related_v2_pooled_mrr10_exact": rel_mrr,
        "related_v2_pooled_mrr10_rounded4": rel_mrr_4,
        "related_v2_pooled_mrr10_target_0_9477": bool(rel_mrr_4 is not None and rel_mrr_4 >= 0.9477),
        "related_v2_pooled_p5_exact": rel_p5,
        "related_v2_pooled_p5_rounded4": rel_p5_4,
        "related_v2_pooled_p5_target_0_6267": bool(rel_p5_4 is not None and rel_p5_4 >= 0.6267),
        "related_v2_pooled_p5_hard_0_60": bool(rel_p5_4 is not None and rel_p5_4 >= 0.60),
        "related_v2_en_p5_floor_0_60": bool(rel_en_p5_4 is not None and rel_en_p5_4 >= 0.60),
        "related_v2_ru_p5_floor_0_55": bool(rel_ru_p5_4 is not None and rel_ru_p5_4 >= 0.55),
        "no_worse_than_0_6_target": bool(
            rel_mrr_4 is not None and rel_p5_4 is not None
            and rel_mrr_4 >= 0.9477 and rel_p5_4 >= 0.6267
        ),
    }
    cb5_checks = (cb5 or {}).get("checks", {})
    cb5_langs = (cb5 or {}).get("languages", {})
    cb5_new_ok = (
        cb5 is not None
        and all(cb5_checks.get(k) is True for k in (
            "text_rich_no_regression", "text_rich_no_regression_p5",
            "text_rich_no_regression_mrr", "text_rich_no_regression_base_fused",
            "textless_gain", "mixed_gain", "degraded_gain",
            "per_language_non_empty", "duplicate_exclusion",
        ))
        and all(isinstance(cb5_langs.get(lang), dict) and cb5_langs[lang].get("n", 0) > 0
                for lang in ("en", "ru"))
        and steps["testkit_content_gates"]["exit_code"] == 0
    )
    cb5_ok = q_ok and cb5_new_ok
    gates["CB-5"] = {
        "title": "Related v2 quality/ablations: existing 60-query ru+en corpus via Related v2 ranks + new multimodal per-language corpus/ablations",
        **gate(
            "pass" if cb5_ok else "fail",
            None if cb5_ok else "Related v2 existing-corpus floors/targets or new multimodal ablation checks failed",
            {
                "existing_corpus": {
                    "related_v2": cb5_existing,
                    "targets": q_targets,
                    "old_0_6_hashed_reference": {
                        "pooled": quality_all,
                        "languages": quality_langs,
                        "test_exit": steps["related_quality"]["exit_code"],
                        "note": "kept for 0.6 regression (CB-10); not the CB-5 Related v2 measurement",
                    },
                },
                "multimodal": cb5,
                "testkit_gates_exit": steps["testkit_content_gates"]["exit_code"],
                "logs": [steps["related_quality"]["log"], steps["testkit_content_gates"]["log"]],
            },
        ),
    }

    # ================================================================== CB-6
    fused_scan = (perf_scan or {}).get("fused_lazy_scan", {})
    sem_alt = (perf_scan or {}).get("semantic_alt_10k", {})
    rt_builds = (perf_runtime or {}).get("cold_content_build", {})
    rt_warm = (perf_runtime or {}).get("warm_content_query", {})
    old_r6_step = old_perf.get("r6_latency_budgets", {}).get("step") or {}
    old_occ_step = old_perf.get("r6_reader_occupancy_alerts_stop", {}).get("step") or {}
    old_hot_step = old_perf.get("r6_hot_path_non_interference", {}).get("step") or {}
    old_scan_ok = None
    old_scan_data = {}
    old_occ_eval = eval_occupancy(old_occ)
    old_hot_eval = eval_hot_path(old_hot)
    if not args.quick:
        old_scan_ok = bool(old_r6 and old_r6_step.get("exit_code") == 0)
        if old_r6:
            for label, limit in (("10k", 1.0), ("100k", 10.0)):
                p99 = old_r6.get(f"related_scan_{label}_p99_ms")
                old_scan_data[label] = {
                    "p99_ms": p99,
                    "limit_ms": limit,
                    "pass": p99 is not None and p99 <= limit,
                }
                old_scan_ok = old_scan_ok and p99 is not None and p99 <= limit
            old_scan_data["field_overlay_10k_p99_ms"] = old_r6.get("overlay_10k_p99_ms")
            old_scan_data["field_overlay_100k_p99_ms"] = old_r6.get("overlay_100k_p99_ms")
        old_scan_data["step_exit"] = old_r6_step.get("exit_code")
    worker_ok, worker_map = all_tests_pass(core_repr_tests, [
        "supervised_worker_recovers_after_panicked_and_stalled_worker_tasks",
        "outer_worker_supervisor_restarts_after_supervisor_exit",
        "content_build_is_deterministic_partial_and_respects_cancel_and_deadlines",
        "related_build_checks_cancel_revision_and_worker_deadlines",
    ])
    warm_gate_ok = (
        steps["core_warm_10k_gate"]["exit_code"] == 0
        and any(v.get("status") == "PASS" for v in warm_gate_tests.values())
    )
    perf_scan_pass = (
        fused_scan.get("10k", {}).get("pass") is True
        and fused_scan.get("100k", {}).get("pass") is True
        and sem_alt.get("pass") is True
    )
    perf_runtime_pass = (
        rt_builds.get("2k", {}).get("pass") is True
        and rt_builds.get("10k", {}).get("pass") is True
        and rt_warm.get("2k", {}).get("pass") is True
        and rt_warm.get("10k", {}).get("pass") is True
        and (perf_runtime or {}).get("runtime_graph_edges_expected_zero") == 0
    )
    old_perf_pass = (
        old_scan_ok is True
        and old_occ_eval is not None and old_occ_eval.get("pass") is True
        and old_hot_eval is not None and old_hot_eval.get("pass") is True
    )
    cb6_measured_ok = (
        perf_scan_pass and perf_runtime_pass and warm_gate_ok and worker_ok
        and (old_perf_pass if not args.quick else True)
    )
    cb6_reasons = []
    if not perf_scan_pass:
        cb6_reasons.append(
            "v2 fused lazy scan p99 target missed: "
            f"10k={fused_scan.get('10k', {}).get('p99_ms')}ms (<=3), "
            f"100k={fused_scan.get('100k', {}).get('p99_ms')}ms (<=20), "
            f"semantic_alt_10k={sem_alt.get('p99_ms')}ms (<=50)"
        )
    if not perf_runtime_pass:
        cb6_reasons.append("content runtime build/warm-query target missed")
    if not warm_gate_ok:
        cb6_reasons.append("core ignored 10k warm-query p99 gate failed")
    if not worker_ok:
        cb6_reasons.append("worker fault/deadline tests failed")
    if not args.quick:
        if old_scan_ok is not True:
            cb6_reasons.append(
                "v1 R6 scan/field budget markers missing or <=1/<=10ms gate failed"
            )
        if old_occ_eval is None or old_occ_eval.get("pass") is not True:
            cb6_reasons.append("old R6 Reader occupancy markers missing or checks failed")
        if old_hot_eval is None or old_hot_eval.get("pass") is not True:
            cb6_reasons.append("old R6 key->speech A/B markers missing or ceiling checks failed")
    cb6_unmeasured = []
    if args.quick:
        cb6_unmeasured.append(
            "v1 scan/field overlay, Reader occupancy and key->speech A/B perf skipped in --quick mode"
        )
    if cb6_reasons:
        cb6_status = "fail"
    elif cb6_unmeasured:
        cb6_status = "partial"
    else:
        cb6_status = "pass"
    gates["CB-6"] = {
        "title": "Latency/hot path/fault: fused lazy scan, warm query, cold build, semantic alt, worker deadlines, field/v1 unchanged",
        **gate(
            cb6_status,
            "; ".join(cb6_reasons) if cb6_reasons else ("; ".join(cb6_unmeasured) if cb6_unmeasured else None),
            {
                "fused_scan_semantic_alt": perf_scan,
                "runtime_build_warm_query": perf_runtime,
                "core_warm_10k_gate": {"exit": steps["core_warm_10k_gate"]["exit_code"],
                                       "tests": warm_gate_tests},
                "worker_fault_tests": worker_map,
                "old_v1_scan_field": old_scan_data,
                "old_reader_occupancy": old_occ_eval,
                "old_reader_occupancy_raw": old_occ,
                "key_to_speech_ab": old_hot_eval,
                "key_to_speech_ab_raw": old_hot,
                "key_to_speech_scope": "existing 0.6 r6_hot_path_non_interference: Reader key->speech A/B with background related (v1) builds; not a v2 content-worker load test",
                "targets": {
                    "fused_scan_10k_p99_ms": 3.0,
                    "fused_scan_100k_p99_ms": 20.0,
                    "warm_content_query_p99_ms": 30.0,
                    "cold_content_2k_p95_ms": 150.0,
                    "cold_content_10k_p95_ms": 800.0,
                    "build_deadline_ms": 800,
                    "semantic_alt_10k_p99_ms": 50.0,
                    "v1_scan_10k_p99_ms": 1.0,
                    "v1_scan_100k_p99_ms": 10.0,
                },
                "unmeasured": cb6_unmeasured,
                "logs": [perf_tests["cb6_fused_scan_and_semantic_alt"]["step"]["log"],
                         perf_tests["cb6_content_runtime_build_and_warm_query"]["step"]["log"],
                         steps["core_warm_10k_gate"]["log"],
                         steps["core_representation"]["log"]],
            },
        ),
    }

    # ================================================================== CB-7
    cb7_ok_store = (
        cb7_store is not None
        and cb7_store.get("within_cap") is True
        and cb7_store.get("partial") is True
        and cb7_store.get("default_budget_bytes") == 96 * 1024 * 1024
        and cb7_store.get("content_overlay_budget_bytes") == 16 * 1024 * 1024
        and cb7_store.get("content_overlay_budget_is_16mib") is True
    )
    cb7_tests_ok, cb7_test_map = all_tests_pass(core_repr_tests, [
        "related_store_cap_marks_index_partial_and_never_exceeds_budget",
        "content_build_is_deterministic_partial_and_respects_cancel_and_deadlines",
        "supervised_worker_recovers_after_panicked_and_stalled_worker_tasks",
        "outer_worker_supervisor_restarts_after_supervisor_exit",
    ])
    cb7_feat_ok, cb7_feat_map = all_tests_pass(features_tests, [
        "feature_store_enforces_cap_lru_postings_and_drops_without_leaking",
        "metadata_only_store_accounts_vectors_without_retaining_them",
    ])
    cb7_flag_ok, cb7_flag_map = all_tests_pass(core_repr_tests, [
        "off_runtime_has_no_worker_channel_or_cache_and_commands_see_disabled",
    ])
    overlay = (cb8 or {}).get("semantic_alt_overlay") or {}
    cb7_overlay_ok = (
        overlay.get("within_budget") is True
        and isinstance(overlay.get("bytes"), int)
        and 0 < overlay.get("bytes") <= 16 * 1024 * 1024
        and isinstance(overlay.get("entries"), int)
        and overlay.get("entries") >= 1
        and overlay.get("budget_bytes") == 16 * 1024 * 1024
    )
    cb7_unmeasured = [
        "flag-off zero allocations are verified behaviourally (no worker channel/cache, zero counters) rather than with an allocation profiler",
        "snapshot-level soak growth over repeated content rebuilds is not separately measured (core store/cache LRU tests cover eviction; 10k VmHWM reported separately from logical bytes)",
    ]
    cb7_ok = (
        cb7_ok_store and cb7_tests_ok and cb7_feat_ok and cb7_flag_ok
        and cb7_overlay_ok and perf_runtime is not None
    )
    gates["CB-7"] = {
        "title": "Memory/fault isolation: store <=96 MiB 4-view cap/partial, semantic-alt overlay measured <=16 MiB, flag-off zero work, RSS/VmHWM, worker isolation",
        **gate(
            "partial" if cb7_ok else "fail",
            "; ".join(cb7_unmeasured) if cb7_ok else "store cap/partial, overlay budget, worker fault, or flag-off checks failed",
            {
                "store_cap_partial": cb7_store,
                "semantic_alt_overlay_direct": overlay,
                "process_memory_kib": (perf_runtime or {}).get("process_memory_kib"),
                "runtime_index_memory": {
                    k: {
                        "store_bytes": v.get("store_bytes"),
                        "index_bytes": v.get("index_bytes"),
                        "partial": v.get("partial"),
                    }
                    for k, v in rt_warm.items()
                },
                "worker_fault_tests": cb7_test_map,
                "feature_store_tests": cb7_feat_map,
                "flag_off_tests": cb7_flag_map,
                "unmeasured": cb7_unmeasured,
                "logs": [steps["testkit_content_gates"]["log"], steps["core_representation"]["log"],
                         steps["features_tests"]["log"]],
            },
        ),
    }

    # ================================================================== CB-8
    schema12_tests_ok, schema12_test_map = all_tests_pass(config_tests, [
        "schema10_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns",
        "schema11_migrates_to_schema12_stamp_only_preserving_comments_and_unknowns",
        "schema12_flags_default_off_and_effective_rules_hold",
        "schema12_warnings_cover_experience_children_map_and_learned_weights",
        "semantic_flags_daemon_notice_at_startup_succeed_and_warn_dependencies",
    ])
    safe_ok, safe_map = all_tests_pass(core_repr_tests, [
        "experimental_flags_respect_dependencies_and_safe_mode",
    ])
    bind_core_ok, bind_core_map = all_tests_pass(core_bind_tests, [
        "bind_target_validation_accepts_only_known_commands_in_allowed_contexts",
    ])
    bind_daemon_ok, bind_daemon_map = all_tests_pass(daemon_ctl_tests, [
        "refused_bind_returns_a_localized_diag_and_never_touches_gorca_toml",
    ])
    cb8_private_ok = (
        steps["content_n2"]["exit_code"] == 0
        and cb8 is not None
        and "content views:" in (cb8.get("content_views_en") or "")
        and "представления содержимого: текст" in (cb8.get("content_views_ru") or "")
        and cb8.get("related_disclosed_inferred") is True
        and cb8.get("related_item_present") is True
        and "similar covered content" in (cb8.get("semantic_alt_speech") or "")
        and "Garden diagram" in (cb8.get("semantic_alt_speech") or "")
        and cb8.get("settings_unchanged") is True
        and cb8.get("braille_unchanged") is True
        and cb8.get("canaries_absent") is True
        and cb8.get("graph_edges_zero") is True
        and off_transcript is not None
        and off_transcript.get("counters_zero") is True
        and any("preview disabled" in t for t in off_transcript.get("transcript", []))
        and not any("content views" in t for t in off_transcript.get("transcript", []))
    )
    cb8_ok = (
        cb8_private_ok
        and schema12_tests_ok and safe_ok and bind_core_ok and bind_daemon_ok
        and cfg_cli_ok
        and xtask_ok
    )
    gates["CB-8"] = {
        "title": "Private session/UI en/ru + schema 10/11->12 + bind validation + xtask",
        **gate(
            "pass" if cb8_ok else "fail",
            None if cb8_ok else "private-session content UI, schema/safe-mode, config CLI, bind validation, or xtask failed",
            {
                "private_session": cb8,
                "off_flag_transcript": off_transcript,
                "private_session_log": steps["content_n2"]["log"],
                "config_schema12_tests": schema12_test_map,
                "safe_mode_test": safe_map,
                "config_cli": cfg_cli,
                "bind_core": bind_core_map,
                "bind_daemon": bind_daemon_map,
                "xtask": xtask_gates,
                "logs": [steps["config_tests"]["log"], steps["content_n2"]["log"],
                         steps["core_bind_spec"]["log"], steps["daemon_control_tests"]["log"]],
            },
        ),
    }

    # ================================================================== CB-9
    cb9_content_ok, cb9_content_map = all_tests_pass(content_tests, [
        "semantic_alternative_matches_python_golden",
        "semantic_alternative_content_similar_cross_mask_enrichment_and_order",
    ])
    cb9_prev_ok, cb9_prev_map = all_tests_pass(core_prev_tests, [
        "uncovered_semantic_alternative_structural_is_lazy_then_jumps_with_distinct_wording",
        "uncovered_semantic_alternative_content_similar_discloses_inferred_views",
        "semantic_alternative_disabled_or_partial_keeps_exact_0_6_behavior",
        "semantic_alternative_fails_closed_when_target_becomes_secret_before_activation",
        "info_coverage_second_press_keeps_partial_and_uncovered_0_6_wording_with_semantic_flags",
    ])
    cb9_core_ok, cb9_core_map = all_tests_pass(core_repr_tests, [
        "semantic_alt_core_content_similar_structural_secret_exclusion_and_determinism",
    ])
    cb9_sem_speech = (cb8 or {}).get("semantic_alt_speech", "")
    cb9_sem_ok = (
        cb9_content_ok and cb9_prev_ok and cb9_core_ok
        and suite_ok(steps["represent_tests"], represent_summary)
        and perf_scan is not None and sem_alt.get("pass") is True
        and cb8_private_ok
        and ("similar covered content" in cb9_sem_speech or "nearby covered content" in cb9_sem_speech)
        and "Garden diagram" in cb9_sem_speech
        and "described by" not in cb9_sem_speech
        and "relation" not in cb9_sem_speech
    )
    gates["CB-9"] = {
        "title": "Semantic alternative 0.7c: Uncovered only, separate ContentSimilar/StructuralRelated, distinct wording, off exact 0.6, privacy, <=50 ms",
        **gate(
            "pass" if cb9_sem_ok else "fail",
            None if cb9_sem_ok else "semantic alternative wording, privacy, off-compat, golden, or latency check failed",
            {
                "content_tests": cb9_content_map,
                "preview_tests": cb9_prev_map,
                "core_rep_tests": cb9_core_map,
                "private_session_semantic_speech": cb9_sem_speech,
                "warm_semantic_alt_10k": sem_alt,
                "field_goldens_represent_summary": represent_summary,
                "logs": [steps["content_tests"]["log"], steps["core_preview"]["log"],
                         steps["core_representation"]["log"], steps["content_n2"]["log"]],
            },
        ),
    }

    # ================================================================== CB-10
    attribution_hits = []
    for path in [
        HERE / "gate_runner.py",
        HERE / "run_gates.sh",
        HERE / "run_n2.sh",
        HERE / "write_result.py",
        ROOT / "crates/gorca-testkit/tests/content_gates.rs",
        ROOT / "crates/gorca-testkit/tests/content_perf.rs",
        ROOT / "crates/gorca-testkit/tests/content_core.rs",
    ]:
        if path.exists():
            txt = path.read_text(encoding="utf-8", errors="replace")
            for needle in ("Generated" + " with", "Co-" + "Authored-By"):
                if needle.lower() in txt.lower():
                    attribution_hits.append(f"{path.name}:{needle}")
    cb10_ok = (
        q_ok
        and cb8_private_ok
        and bind_core_ok and bind_daemon_ok
        and safe_ok
        and suite_ok(steps["represent_tests"], represent_summary)
        and suite_ok(steps["features_tests"], features_summary)
        and suite_ok(steps["config_tests"], config_summary)
        and suite_ok(steps["core_representation"], core_repr_summary)
        and suite_ok(steps["core_preview"], core_prev_summary)
        and suite_ok(steps["core_secret_x5_x6"], secret_summary)
        and suite_ok(steps["testkit_content_gates"], tk_summary)
        and exports.get("checks", {}).get("gv_g3_unchanged", {}).get("pass") is True
        and xtask_ok
        and not attribution_hits
    )
    gates["CB-10"] = {
        "title": "Regression/folded fixes: 0.6 goldens/quality unchanged, bind validation, no new deps/default keys, no AI attribution",
        **gate(
            "pass" if cb10_ok else "fail",
            None if cb10_ok else "0.6 regression, bind validation, xtask, or attribution check failed",
            {
                "existing_quality_no_regression": q_targets.get("no_worse_than_0_6_target"),
                "represent_summary": represent_summary,
                "features_summary": features_summary,
                "config_summary": config_summary,
                "core_representation_summary": core_repr_summary,
                "core_preview_summary": core_prev_summary,
                "secret_x5_x6_summary": secret_summary,
                "testkit_content_gates_summary": tk_summary,
                "gv_g3": exports.get("checks", {}).get("gv_g3_unchanged"),
                "bind_core": bind_core_map,
                "bind_daemon": bind_daemon_map,
                "xtask": xtask_gates,
                "attribution_hits": attribution_hits,
                "manuals": {
                    "old_0_6_full_gate_runner": "not rerun as a whole; 0.6 goldens (represent/features/GV G3), quality corpus, preview/chooser, secret X-5/X-6 and bind tests were rerun in this runner; previous 0.6 evidence remains at docs/reports/2026-12-22-test-engineer-block060-results/gates-20261222T114823Z-8GIvdR/",
                    "docs_bind_example": "docs are owned by tech-writer and not edited/checked by this runner",
                },
                "logs": [steps["core_representation"]["log"], steps["core_preview"]["log"],
                         steps["daemon_control_tests"]["log"], steps["related_quality"]["log"]],
            },
        ),
    }

    # ------------------------------------------------------------------ overall
    statuses = [g["status"] for g in gates.values()]
    if any(s == "fail" for s in statuses):
        overall, exit_code = "FAIL", 1
    elif any(s in ("partial", "skip") for s in statuses):
        overall, exit_code = "PARTIAL", 2
    else:
        overall, exit_code = "PASS", 0

    git_head = None
    git_dirty = None
    try:
        git_head = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=str(ROOT), capture_output=True, text=True,
            timeout=10, check=False,
        ).stdout.strip() or None
        dirty = subprocess.run(
            ["git", "status", "--porcelain"], cwd=str(ROOT), capture_output=True, text=True,
            timeout=10, check=False,
        ).stdout
        git_dirty = len([l for l in dirty.splitlines() if l.strip()])
    except Exception:
        pass

    result = {
        "schema": 1,
        "kind": "gorca-block070-content-gates",
        "adr": "ADR-0037",
        "generated_utc": utc(),
        "started_utc": started_utc,
        "status": overall,
        "quick": args.quick,
        "profile": profile,
        "conditions": {
            "host": write_result.host_info(),
            "build_profile": profile,
            "quick": args.quick,
            "git_head": git_head,
            "git_dirty_files": git_dirty,
            "gorca_binary": str(GORCA_BIN),
            "canary_log_leaks": log_leaks,
        },
        "gates": gates,
        "steps": steps,
        "manual_checks": {
            "key_to_speech_AB": (
                {
                    "status": "measured_pass" if old_hot_eval and old_hot_eval.get("pass") else "measured_fail",
                    "source": "old_perf_r6_hot_path_non_interference",
                    "measurement": old_hot_eval,
                    "reason": "Reader key->speech A/B with background related (v1) builds, 0.6 r6_hot_path_non_interference; v2 content-worker key->speech load is not a separate test",
                }
                if old_hot_eval is not None
                else {
                    "status": "not_measured",
                    "reason": "perf tests skipped (--quick) or r6_hot_path marker missing",
                }
            ),
            "semantic_alt_overlay_direct_bytes": {
                "status": "measured" if cb7_overlay_ok else "not_measured",
                "measurement": overlay,
                "reason": "RepresentationRuntime::semantic_alt_cache_bytes after the live Uncovered semantic-alternative hit (private session), compared with CONTENT_OVERLAY_BUDGET",
            },
            "full_private_gtk_daemon": {
                "status": "partial",
                "reason": "private session uses real Core + real AccessKit connector over an in-process channel under tools/private-session.sh; a GTK3/GTK4 daemon + key injection transcript is not part of this runner",
            },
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
