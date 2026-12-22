#!/usr/bin/env python3
"""Block 0.6.0 representation-preview release-gate evidence runner (ADR-0036 section 9).

Runs the Python reference reproducibility check, Rust math/vector/config/private-session suites,
the deterministic field/graph export CLI checks, the G1 graph bench, the testkit measurement
gates (R-4/R-7/R-8/R-9), related quality, the chooser/JumpTo private-session integration and the
xtask gates, and writes one `gates-result.json` plus one log per step under a unique run
directory. Results are never overwritten; failing runs stay beside later reruns.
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


def parse_g1(log):
    text = Path(log).read_text(encoding="utf-8", errors="replace")
    out = {}
    for m in re.finditer(
        r"n=(\d+) nodes=(\d+) edges=(\d+) best=([0-9.]+)ms median=([0-9.]+)ms p99=([0-9.]+)ms",
        text,
    ):
        out[m.group(1)] = {
            "nodes": int(m.group(2)),
            "edges": int(m.group(3)),
            "best_ms": float(m.group(4)),
            "median_ms": float(m.group(5)),
            "p99_ms": float(m.group(6)),
        }
    return out


def median(values):
    if not values:
        return None
    ordered = sorted(values)
    mid = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[mid]
    return (ordered[mid - 1] + ordered[mid]) / 2.0


def g1_aggregate(runs):
    out = {}
    for n in ("10000", "100000"):
        parsed = [r["parsed"] for r in runs if n in r["parsed"]]
        if len(parsed) != len(runs) or not parsed:
            out[n] = None
            continue
        medians = [p[n]["median_ms"] for p in parsed]
        p99s = [p[n]["p99_ms"] for p in parsed]
        bests = [p[n]["best_ms"] for p in parsed]
        out[n] = {
            "runs": len(parsed),
            "median_ms": round(median(medians), 3),
            "median_p99_ms": round(median(p99s), 3),
            "run_median_ms": medians,
            "run_p99_ms": p99s,
            "run_best_ms": bests,
            "min_median_ms": min(medians),
            "max_median_ms": max(medians),
            "min_p99_ms": min(p99s),
            "max_p99_ms": max(p99s),
            "nodes": [p[n]["nodes"] for p in parsed],
            "edges": [p[n]["edges"] for p in parsed],
        }
    return out


def g1_medians_ok(agg):
    for n, base in G1_BASELINE.items():
        entry = agg.get(n)
        if entry is None:
            return False
        if entry["nodes"] != [int(n)] * entry["runs"]:
            return False
        if not all(edges > int(n) for edges in entry["edges"]):
            return False
        if entry["median_ms"] > base["median_ms"] * G1_FACTOR:
            return False
    return True


def g1_p99_ok(agg):
    for n, base in G1_BASELINE.items():
        entry = agg.get(n)
        if entry is None:
            return False
        if entry["median_p99_ms"] > base["p99_ms"] * G1_FACTOR:
            return False
    return True


def g1_attempt_ok(agg, runs):
    return all(r["step"]["exit_code"] == 0 for r in runs) and g1_medians_ok(agg) and g1_p99_ok(agg)


CANARIES = [
    "CANARY-PASSWORD",
    "CANARY-SECRET",
    "CANARY-TEXT",
    "CANARY-NAME",
    "CANARY-X11",
    "CANARY-TOKEN",
    "CANARY-APP",
    "CANARY-TERM",
]

GRAPH_CANARIES = [
    "S17-PASSWORD-CANARY",
    "S17-TEXT-CANARY",
    "S17-X11-CANARY",
    "S17-TERM-CANARY",
    "terminal-canary",
    "S17 Graph Page",
    "Visible button",
    "Visible label",
    "Password:",
]

# Fixed persistent key for the G3 graph-export golden. Hash fields are decimal u64, so a random
# key changes both the values and sometimes the byte length (2597..2601+ B); pinning the key
# makes the exact bytes/sha deterministic and reproducible. A separate random-key run below
# checks determinism-per-state-dir and size bounds without asserting an exact byte count.
G3_FIXED_KEY_HEX = "0123456789abcdef0123456789abcdef"
G3_EXPECTED_BYTES = 2597
G3_EXPECTED_SHA256 = "b3b91dd68eb3608a86b1b7b92e8c33e7cec27d08db3fbd382474f9e5504b5de5"
G3_EXPECTED_NODES = 6
G3_EXPECTED_EDGES = 18
G3_RANDOM_SIZE_MIN = 2400
G3_RANDOM_SIZE_MAX = 2800

G1_BASELINE = {
    "10000": {"median_ms": 2.404, "p99_ms": 3.115},
    "100000": {"median_ms": 22.465, "p99_ms": 23.511},
}
G1_FACTOR = 1.25
G1_RUNS_PER_BATCH = 5
G1_PROTOCOL = {
    "bench": "cargo bench -p gorca-graph --bench graph_snapshot",
    "within_run_warmup": 2,
    "within_run_iterations": {"10000": 30, "100000": 12},
    "within_run_percentile": "bench reports median and p99 of post-warmup samples (10k: 28 samples, 100k: 10 samples; p99 index is second-highest in both)",
    "across_runs": "median of per-run medians and median of per-run p99s over 5 independent processes",
    "threshold": "across-run median(median) and median(p99) <= 1.25 * G1 baseline",
    "retry_on_noise": "one fresh 5-run batch is allowed only when all per-run medians pass and only p99 failed; both batches and all raw runs are kept and reported",
}


def write_fixtures(fxdir):
    fxdir.mkdir(parents=True, exist_ok=True)
    privacy = {
        "scope": "doc:4",
        "revision": 9,
        "meta": {"app": "firefox.desktop", "toolkit": "gecko", "app_sensitive": False},
        "nodes": [
            {"id": 1, "parent": None, "role": 21, "name": "Page"},
            {"id": 2, "parent": 1, "role": 49, "name": "CANARY-NAME", "text": "CANARY-TEXT"},
            {"id": 3, "parent": 1, "role": 39, "name": "Formula CANARY-NAME"},
            {
                "id": 4,
                "parent": 1,
                "role": 70,
                "name": "CANARY-PASSWORD",
                "text": "CANARY-SECRET",
                "secret": True,
            },
            {
                "id": 5,
                "parent": 1,
                "role": 81,
                "name": "Password: CANARY-X11",
                "text": "CANARY-TOKEN\nAuthorization: Bearer eyJhbGciOiJIUzI1NiJ9",
            },
            {"id": 6, "parent": 1, "role": 78, "name": "CANARY-TERM", "text": "CANARY-TERM line"},
        ],
        "relations": [],
    }
    sensitive = {
        "scope": "doc:4",
        "revision": 1,
        "meta": {"app": "vault.desktop", "toolkit": "gtk", "app_sensitive": True},
        "nodes": [
            {"id": 1, "parent": None, "role": 49, "name": "CANARY-APP", "text": "CANARY-SECRET"},
            {"id": 2, "parent": 1, "role": 49, "name": "CANARY-NAME", "text": "CANARY-TEXT"},
        ],
        "relations": [],
    }
    p1 = fxdir / "privacy.json"
    p2 = fxdir / "sensitive.json"
    p1.write_text(json.dumps(privacy, indent=2) + "\n", encoding="utf-8")
    p2.write_text(json.dumps(sensitive, indent=2) + "\n", encoding="utf-8")
    return p1, p2


def scan_text(path):
    data = Path(path).read_bytes()
    text = data.decode("utf-8", errors="replace")
    return [c for c in CANARIES if c in text or c in data.decode("latin-1", errors="ignore")]


def graph_export_info(path):
    text = Path(path).read_text(encoding="utf-8", errors="replace")
    canaries = [c for c in GRAPH_CANARIES if c in text]
    kinds = {}
    valid = True
    for line in text.splitlines():
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            valid = False
            continue
        kind = obj.get("kind")
        if kind not in ("node", "edge"):
            valid = False
        kinds[kind] = kinds.get(kind, 0) + 1
    return {
        "canaries": canaries,
        "valid_jsonl": valid and bool(text.splitlines()),
        "nodes": kinds.get("node", 0),
        "edges": kinds.get("edge", 0),
    }


def parse_field_header(path):
    first = Path(path).read_text(encoding="utf-8", errors="replace").splitlines()[0]
    return json.loads(first)


def main():
    global RUN_DIR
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
    gorca_bin = ROOT / "target" / profile / "gorca"

    # ------------------------------------------------------------------ build daemon binary
    steps["build_gorca"] = run_step(
        "build_gorca",
        ["cargo", "build"] + prof + ["-p", "gorca-daemon", "--bin", "gorca"],
        1800,
    )
    bin_ok = steps["build_gorca"]["exit_code"] == 0 and gorca_bin.exists()

    # ------------------------------------------------------------------ R-1 math/vectors
    steps["represent_tests"] = run_step(
        "represent_tests",
        ["cargo", "test"] + prof + ["-p", "gorca-represent"],
        900,
    )
    rep_tests, rep_summary, _ = log_info(steps["represent_tests"]["log"])
    ref_dir = RUN_DIR / "reference"
    ref_dir.mkdir(exist_ok=True)
    src_ref = ROOT / "tools/research/representation"
    shutil.copy2(src_ref / "reference.py", ref_dir / "reference.py")
    shutil.copy2(src_ref / "vectors.json", ref_dir / "vectors.json")
    steps["python_reference"] = run_step(
        "python_reference",
        [sys.executable, "reference.py"],
        120,
        cwd=ref_dir,
    )
    tracked_vectors = src_ref / "vectors.json"
    produced_vectors = ref_dir / "vectors.json"
    py_match = (
        steps["python_reference"]["exit_code"] == 0
        and produced_vectors.exists()
        and tracked_vectors.read_bytes() == produced_vectors.read_bytes()
    )
    r1_ok = (
        steps["represent_tests"]["exit_code"] == 0
        and rep_summary is not None
        and rep_summary["failed"] == 0
        and rep_summary["passed"] > 0
        and py_match
        and any("phi_goldens" in n for n in rep_tests)
        and any("printed_eq4_negative" in n for n in rep_tests)
        and any("da_goldens" in n for n in rep_tests)
    )
    gates["R-1"] = {
        "title": "Math goldens/properties/negative + Python reference",
        **gate(
            "pass" if r1_ok else "fail",
            None if r1_ok else "gorca-represent tests failed or Python reference drifted",
            {
                "represent_summary": rep_summary,
                "golden_tests": {
                    k: v
                    for k, v in rep_tests.items()
                    if any(t in k for t in ("golden", "negative", "vector", "python", "property"))
                },
                "python_reference": {
                    "exit_code": steps["python_reference"]["exit_code"],
                    "byte_equal": py_match,
                    "tracked_sha256": sha256_file(tracked_vectors),
                    "produced_sha256": sha256_file(produced_vectors)
                    if produced_vectors.exists()
                    else None,
                    "tracked_bytes": tracked_vectors.stat().st_size,
                    "produced_bytes": produced_vectors.stat().st_size
                    if produced_vectors.exists()
                    else None,
                },
                "logs": [steps["represent_tests"]["log"], steps["python_reference"]["log"]],
            },
        ),
    }

    # ------------------------------------------------------------------ R-2 export determinism/privacy
    fxdir = RUN_DIR / "fixtures"
    privacy_fx, sensitive_fx = write_fixtures(fxdir)
    state_dir = RUN_DIR / "export-state"
    state_dir.mkdir(exist_ok=True)
    export_dir = RUN_DIR / "exports"
    export_dir.mkdir(exist_ok=True)
    export = {"commands": []}
    export_ok = bin_ok

    def run_gorca(name, args, timeout=60):
        step = run_step(name, [str(gorca_bin)] + args, timeout)
        export["commands"].append({"name": name, "cmd": [str(gorca_bin)] + args, "step": step})
        return step

    if bin_ok:
        out1 = export_dir / "field-privacy-1.jsonl"
        out2 = export_dir / "field-privacy-2.jsonl"
        e1 = run_gorca(
            "field_export_1",
            ["debug", "field-export", "--fixture", str(privacy_fx), "--scope", "doc:4",
             "--format", "jsonl", "--out", str(out1), "--state-dir", str(state_dir)],
        )
        e2 = run_gorca(
            "field_export_2",
            ["debug", "field-export", "--fixture", str(privacy_fx), "--scope", "doc:4",
             "--format", "jsonl", "--out", str(out2), "--state-dir", str(state_dir)],
        )
        same = out1.exists() and out2.exists() and out1.read_bytes() == out2.read_bytes()
        canaries1 = scan_text(out1) if out1.exists() else list(CANARIES)
        mode1 = stat.S_IMODE(out1.stat().st_mode) if out1.exists() else None
        header = parse_field_header(out1) if out1.exists() else {}
        text1 = out1.read_text(encoding="utf-8", errors="replace") if out1.exists() else ""
        export.update(
            {
                "privacy_byte_equal": same,
                "privacy_canaries": canaries1,
                "privacy_mode": mode1,
                "privacy_header": header,
                "privacy_has_redacted": '"redacted":true' in text1
                and '"status":"redacted"' in text1,
                "privacy_bytes": out1.stat().st_size if out1.exists() else None,
            }
        )
        # Truncation
        trunc = export_dir / "field-trunc.jsonl"
        et = run_gorca(
            "field_export_trunc",
            ["debug", "field-export", "--fixture", str(privacy_fx), "--scope", "doc:4",
             "--format", "jsonl", "--max-nodes", "2", "--out", str(trunc)],
        )
        t_text = trunc.read_text(encoding="utf-8", errors="replace") if trunc.exists() else ""
        t_header = parse_field_header(trunc) if trunc.exists() else {}
        t_nodes = sum(1 for l in t_text.splitlines() if l.startswith('{"kind":"node"'))
        export["truncation"] = {
            "exit_code": et["exit_code"],
            "truncated_flag": t_header.get("truncated"),
            "node_records": t_nodes,
            "canaries": scan_text(trunc) if trunc.exists() else list(CANARIES),
        }
        # Fail closed without --fixture
        nofx = run_gorca("field_export_no_fixture", ["debug", "field-export", "--format", "jsonl"])
        nofx_text = Path(nofx["log"]).read_text(encoding="utf-8", errors="replace")
        export["no_fixture"] = {
            "exit_code": nofx["exit_code"],
            "mentions_fixture": "--fixture" in nofx_text,
            "output": nofx_text[-600:],
        }
        # Sensitive app: every node redacted, no canary
        sens = export_dir / "field-sensitive.jsonl"
        es = run_gorca(
            "field_export_sensitive",
            ["debug", "field-export", "--fixture", str(sensitive_fx), "--scope", "doc:4",
             "--format", "jsonl", "--out", str(sens)],
        )
        s_text = sens.read_text(encoding="utf-8", errors="replace") if sens.exists() else ""
        s_nodes = [json.loads(l) for l in s_text.splitlines() if l.startswith('{"kind":"node"')]
        export["sensitive"] = {
            "exit_code": es["exit_code"],
            "canaries": scan_text(sens) if sens.exists() else list(CANARIES),
            "node_records": len(s_nodes),
            "all_redacted": bool(s_nodes) and all(n.get("redacted") is True for n in s_nodes),
            "all_status_redacted": bool(s_nodes)
            and all(n.get("status") == "redacted" for n in s_nodes),
        }
        # Scope mismatch fails before writing.
        mismatch = run_gorca(
            "field_export_scope_mismatch",
            ["debug", "field-export", "--fixture", str(privacy_fx), "--scope", "doc:99",
             "--format", "jsonl"],
        )
        export["scope_mismatch_exit"] = mismatch["exit_code"]
        # G3 graph-export golden with a fixed persistent key: deterministic bytes/sha.
        g3_fixture = ROOT / "tests/parity/fixtures/graph-doc-canary.json"
        g3_dir1 = export_dir / "g3-1.jsonl"
        g3_dir2 = export_dir / "g3-2.jsonl"
        gstate = export_dir / "g3-state"
        gstate.mkdir(parents=True, exist_ok=True)
        key_file = gstate / "graph-key"
        key_file.write_text(G3_FIXED_KEY_HEX + "\n", encoding="utf-8")
        os.chmod(key_file, 0o600)
        g1 = run_gorca(
            "graph_export_1",
            ["debug", "graph-export", "--fixture", str(g3_fixture), "--scope", "doc:4",
             "--format", "jsonl", "--state-dir", str(gstate), "--out", str(g3_dir1)],
        )
        g2 = run_gorca(
            "graph_export_2",
            ["debug", "graph-export", "--fixture", str(g3_fixture), "--scope", "doc:4",
             "--format", "jsonl", "--state-dir", str(gstate), "--out", str(g3_dir2)],
        )
        g3_same = g3_dir1.exists() and g3_dir2.exists() and g3_dir1.read_bytes() == g3_dir2.read_bytes()
        g3_size = g3_dir1.stat().st_size if g3_dir1.exists() else None
        g3_sha = sha256_file(g3_dir1) if g3_dir1.exists() else None
        g3_info = graph_export_info(g3_dir1) if g3_dir1.exists() else {}
        g3_fixed_ok = (
            g3_same
            and g3_size == G3_EXPECTED_BYTES
            and g3_sha == G3_EXPECTED_SHA256
            and g3_info.get("valid_jsonl") is True
            and g3_info.get("nodes") == G3_EXPECTED_NODES
            and g3_info.get("edges") == G3_EXPECTED_EDGES
            and not g3_info.get("canaries")
        )
        # Random-key runs: same state dir must still be byte-equal; a random key changes hash
        # decimal lengths, so assert structural counts and a size band instead of an exact size.
        rstate = export_dir / "g3-random-state"
        rstate.mkdir(parents=True, exist_ok=True)
        r1_out = export_dir / "g3-random-1.jsonl"
        r2_out = export_dir / "g3-random-2.jsonl"
        gr1 = run_gorca(
            "graph_export_random_1",
            ["debug", "graph-export", "--fixture", str(g3_fixture), "--scope", "doc:4",
             "--format", "jsonl", "--state-dir", str(rstate), "--out", str(r1_out)],
        )
        gr2 = run_gorca(
            "graph_export_random_2",
            ["debug", "graph-export", "--fixture", str(g3_fixture), "--scope", "doc:4",
             "--format", "jsonl", "--state-dir", str(rstate), "--out", str(r2_out)],
        )
        r_same = r1_out.exists() and r2_out.exists() and r1_out.read_bytes() == r2_out.read_bytes()
        r_sizes = [
            p.stat().st_size if p.exists() else None for p in (r1_out, r2_out)
        ]
        r_info = graph_export_info(r1_out) if r1_out.exists() else {}
        r_bounds_ok = (
            all(s is not None and G3_RANDOM_SIZE_MIN <= s <= G3_RANDOM_SIZE_MAX for s in r_sizes)
        )
        export["g3"] = {
            "exit_codes": [g1["exit_code"], g2["exit_code"]],
            "byte_equal": g3_same,
            "bytes": g3_size,
            "expected_bytes": G3_EXPECTED_BYTES,
            "sha256": g3_sha,
            "expected_sha256": G3_EXPECTED_SHA256,
            "fixed_key_hex": G3_FIXED_KEY_HEX,
            "fixed_ok": g3_fixed_ok,
            "info": g3_info,
            "note": "previous 2601 B / ee8ad235... was a random-key instance; decimal u64 hash fields vary in length by key, so the fixed-key golden is 2597 B",
            "random_key_check": {
                "exit_codes": [gr1["exit_code"], gr2["exit_code"]],
                "byte_equal": r_same,
                "sizes": r_sizes,
                "size_bounds": [G3_RANDOM_SIZE_MIN, G3_RANDOM_SIZE_MAX],
                "within_bounds": r_bounds_ok,
                "info": r_info,
            },
        }
        export_ok = (
            e1["exit_code"] == 0
            and e2["exit_code"] == 0
            and same
            and not canaries1
            and mode1 == 0o600
            and header.get("schema") == "gorca.field.v1"
            and not header.get("truncated", True)
            and export["privacy_has_redacted"]
            and export["truncation"]["exit_code"] == 0
            and export["truncation"]["truncated_flag"] is True
            and export["truncation"]["node_records"] <= 2
            and not export["truncation"]["canaries"]
            and export["no_fixture"]["exit_code"] != 0
            and export["no_fixture"]["mentions_fixture"]
            and export["sensitive"]["exit_code"] == 0
            and not export["sensitive"]["canaries"]
            and export["sensitive"]["all_redacted"]
            and export["sensitive"]["all_status_redacted"]
            and export["scope_mismatch_exit"] != 0
            and export["g3"]["exit_codes"] == [0, 0]
            and g3_fixed_ok
            and export["g3"]["random_key_check"]["exit_codes"] == [0, 0]
            and r_same
            and r_bounds_ok
            and r_info.get("valid_jsonl") is True
            and r_info.get("nodes") == G3_EXPECTED_NODES
            and r_info.get("edges") == G3_EXPECTED_EDGES
            and not r_info.get("canaries")
        )
    steps["field_export"] = {"exit_code": 0 if export_ok else 1, "artifacts": str(export_dir)}
    gates["R-2"] = {
        "title": "Field JSONL determinism/format/privacy + GV G3 unchanged",
        **gate(
            "pass" if export_ok else "fail",
            None if export_ok else "field/graph export checks failed",
            {**export, "fixtures_dir": str(fxdir), "exports_dir": str(export_dir)},
        ),
    }

    # ------------------------------------------------------------------ R-3 privacy canaries (core + features)
    steps["core_representation"] = run_step(
        "core_representation",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "representation"],
        900,
    )
    core_repr_tests, core_repr_summary, _ = log_info(steps["core_representation"]["log"])
    steps["core_preview"] = run_step(
        "core_preview",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--lib", "commands::tests::preview"],
        900,
    )
    core_prev_tests, core_prev_summary, _ = log_info(steps["core_preview"]["log"])
    steps["testkit_gates"] = run_step(
        "testkit_gates",
        ["cargo", "test"] + prof + ["-p", "gorca-testkit", "--test", "representation_gates"]
        + ["--", "--include-ignored", "--nocapture", "--test-threads=1"],
        1800,
    )
    tk_tests, tk_summary, _ = log_info(steps["testkit_gates"]["log"])
    r4_markers = find_markers(steps["testkit_gates"]["log"], "GATE_R4 ")
    r8_store_markers = find_markers(steps["testkit_gates"]["log"], "GATE_R8_STORE ")
    r7_markers = find_markers(steps["testkit_gates"]["log"], "GATE_R7 ")
    r9_markers = find_markers(steps["testkit_gates"]["log"], "GATE_R9 ")
    r4 = r4_markers[-1] if r4_markers else None
    r8_store = r8_store_markers[-1] if r8_store_markers else None
    r7 = r7_markers[-1] if r7_markers else None
    r9 = r9_markers[-1] if r9_markers else None
    live_tests = [
        n for n in core_repr_tests if any(t in n for t in ("privacy", "canar", "secret", "redacted"))
    ]
    priv_ok = (
        steps["core_representation"]["exit_code"] == 0
        and core_repr_summary is not None
        and core_repr_summary["failed"] == 0
        and all(core_repr_tests.get(n, {}).get("status") == "PASS" for n in live_tests)
        and any("privacy_canaries" in n for n in core_repr_tests)
        and tk_tests.get("feature_privacy_policy_excludes_before_keys_and_vectors_and_hides_text", {}).get("status") == "PASS"
        and export.get("privacy_byte_equal") is True
        and not export.get("privacy_canaries")
    )
    if priv_ok:
        r3_reason = None
    elif steps["core_representation"]["exit_code"] != 0 and all(
        core_repr_tests.get(n, {}).get("status") == "PASS" for n in live_tests
    ):
        r3_reason = (
            f"gorca-core representation suite exited {steps['core_representation']['exit_code']}; "
            "privacy assert tests and export scans themselves passed"
        )
    else:
        r3_reason = "privacy canary tests or export scan failed"
    gates["R-3"] = {
        "title": "Privacy canaries (field/export/features/related/chooser/explain)",
        **gate(
            "pass" if priv_ok else "fail",
            r3_reason,
            {
                "core_secret_tests": {n: core_repr_tests.get(n) for n in live_tests},
                "core_representation_summary": core_repr_summary,
                "feature_privacy_test": tk_tests.get(
                    "feature_privacy_policy_excludes_before_keys_and_vectors_and_hides_text"
                ),
                "export_canaries": export.get("privacy_canaries"),
                "export_sensitive_canaries": export.get("sensitive", {}).get("canaries"),
                "logs": [
                    steps["core_representation"]["log"],
                    steps["testkit_gates"]["log"],
                ],
            },
        ),
    }

    # ------------------------------------------------------------------ G1 graph bench
    # A single synthetic build run has few samples and its reported p99 is ~second-highest of
    # 28 (10k) / 10 (100k), so one scheduler preemption can move it behind a single threshold.
    # Measure 5 independent processes per batch and gate on the across-run median of the
    # per-run medians/p99s; keep every raw run and allow one fresh batch only for a p99-only
    # noise failure whose per-run medians all pass. See G1_PROTOCOL.
    g1_runs_per_batch = 1 if args.quick else G1_RUNS_PER_BATCH
    max_g1_attempts = 1 if args.quick else 2
    g1_attempts = []
    for attempt in range(1, max_g1_attempts + 1):
        runs = []
        for idx in range(1, g1_runs_per_batch + 1):
            step = run_step(
                f"g1_bench_a{attempt}_r{idx}",
                ["cargo", "bench", "-p", "gorca-graph", "--bench", "graph_snapshot"],
                900,
            )
            runs.append({"step": step, "parsed": parse_g1(step["log"])})
        agg = g1_aggregate(runs)
        med_ok = g1_medians_ok(agg)
        p99_ok = g1_p99_ok(agg)
        passed = g1_attempt_ok(agg, runs)
        g1_attempts.append(
            {
                "attempt": attempt,
                "runs": runs,
                "aggregate": agg,
                "medians_within_25pct": med_ok,
                "p99_within_25pct": p99_ok,
                "pass": passed,
                "retry_triggered": False,
            }
        )
        if passed or args.quick or not med_ok:
            break
        g1_attempts[-1]["retry_triggered"] = True
    g1_accepted = [a for a in g1_attempts if a["pass"]]
    g1_ok = bool(g1_accepted)
    accepted_g1 = g1_accepted[-1] if g1_accepted else g1_attempts[-1]
    g1 = accepted_g1["aggregate"]
    g1_logs = [r["step"]["log"] for a in g1_attempts for r in a["runs"]]
    steps["g1_bench"] = {
        "protocol": G1_PROTOCOL,
        "runs_per_batch": g1_runs_per_batch,
        "attempts": g1_attempts,
        "accepted_attempt": accepted_g1["attempt"] if g1_ok else None,
        "pass": g1_ok,
    }

    # ------------------------------------------------------------------ R-4 field latency
    if r4 and profile == "release":
        r4_ok = (
            steps["testkit_gates"]["exit_code"] == 0
            and tk_tests.get("r4_overlay_and_cold_field_build", {}).get("status") == "PASS"
            and r4["overlay_10k_p99_ms"] <= 1.0
            and r4["overlay_100k_p99_ms"] <= 10.0
            and r4["cold_10k_p95_ms"] <= 50.0
            and r4["cold_100k_p95_ms"] <= 200.0
            and g1_ok
        )
        r4_status = "pass" if r4_ok else "fail"
        r4_reason = None if r4_ok else "R-4 overlay/cold threshold or G1 regression"
    elif r4:
        r4_status = "partial"
        r4_reason = "debug profile: latency thresholds are only meaningful in release"
        r4_ok = False
    else:
        r4_status = "fail"
        r4_reason = "GATE_R4 measurement missing"
        r4_ok = False
    gates["R-4"] = {
        "title": "Field overlay/cold build + G1 baseline",
        **gate(
            r4_status,
            r4_reason,
            {
                "field": r4,
                "g1_bench": g1,
                "g1_baseline": G1_BASELINE,
                "g1_protocol": G1_PROTOCOL,
                "g1_within_25pct": g1_ok,
                "g1_attempts": g1_attempts,
                "g1_logs": g1_logs,
                "gates": {
                    "overlay_10k_p99_ms_le": 1.0,
                    "overlay_100k_p99_ms_le": 10.0,
                    "cold_10k_p95_ms_le": 50.0,
                    "cold_100k_p95_ms_le": 200.0,
                },
                "log": steps["testkit_gates"]["log"],
            },
        ),
    }

    # ------------------------------------------------------------------ R-10 private session execution (N2)
    n2_result_path = RUN_DIR / "representation-n2" / "n2-result.json"
    steps["representation_n2"] = run_step(
        "representation_n2",
        [str(ROOT / "tests/harness/representation/run_n2.sh")],
        900,
        env_extra={
            "GORCA_REPR_N2_DIR": RUN_DIR / "representation-n2",
            "GORCA_REPR_N2_RESULT_JSON": n2_result_path,
            "GORCA_REPR_PROFILE": profile,
        },
    )
    n2_result = None
    if n2_result_path.exists():
        n2_result = json.loads(n2_result_path.read_text(encoding="utf-8"))
    n2_tests = n2_result.get("tests", {}) if n2_result else {}

    # ------------------------------------------------------------------ R-5 chooser/command latency
    r5_markers = find_markers(steps["representation_n2"]["log"], "GATE_R5 ")
    r5 = r5_markers[-1] if r5_markers else None
    r5_test = n2_tests.get("r5_chooser_command_latency", {})
    if r5 and profile == "release":
        r5_ok = (
            n2_result is not None
            and r5_test.get("status") == "PASS"
            and r5.get("coverage_list_open_p99_ms", 1e9) <= 15.0
            and r5.get("info_coverage_p99_ms", 1e9) <= 5.0
            and r5.get("coverage_alternative_p99_ms", 1e9) <= 5.0
            and r5.get("cold_chooser_deadline_ms", 1e9) <= 255.0
        )
        r5_status = "pass" if r5_ok else "fail"
        r5_reason = None if r5_ok else "R-5 warm/cold chooser latency threshold exceeded or test failed"
    elif r5:
        r5_status, r5_reason = "partial", "debug profile: timing thresholds require release"
    else:
        r5_status, r5_reason = "partial", "chooser/command latency measurement not present in this run"
    gates["R-5"] = {
        "title": "Chooser/command latency",
        **gate(
            r5_status,
            r5_reason,
            {
                "measurements": r5,
                "gates": {
                    "coverage_list_open_p99_ms_le": 15.0,
                    "info_coverage_p99_ms_le": 5.0,
                    "coverage_alternative_p99_ms_le": 5.0,
                    "cold_chooser_deadline_ms_le": 255.0,
                },
                "test": r5_test,
                "n2_status": n2_result.get("status") if n2_result else None,
                "log": steps["representation_n2"]["log"],
            },
        ),
    }

    # ------------------------------------------------------------------ R-6 hot path
    gates["R-6"] = {
        "title": "Hot-path non-interference (key -> speech p99)",
        "status": "partial",
        "reason": "requires a labelled-host A/B key->speech measurement with background builds; not measured by this evidence runner (see perf-engineer evidence)",
        "measurements": {"key_to_speech_p99_ms": None, "delta_p99_ms": None},
    }

    # ------------------------------------------------------------------ R-7 faults
    if r7:
        r7_ok = (
            steps["testkit_gates"]["exit_code"] == 0
            and tk_tests.get("r7_absolute_deadline_expiry_retry_and_bounded_queue", {}).get("status") == "PASS"
            and r7.get("expired_reply") == "Timeout"
            and str(r7.get("lookup_after_expiry", "")).startswith("Failed(Timeout")
            and r7.get("retry_after_expiry") == "Pending"
            and r7.get("retry_queued") is True
            and r7.get("queue_accepted") == r7.get("queue_capacity")
            and r7.get("queue_rejected", 0) >= 1
            and r7.get("heavy_reply") == "Timeout"
            and r7.get("heavy_reply_elapsed_ms", 1e9) <= 1 + 5 + 20
            and not str(r7.get("dead_worker_lookup", "")).startswith("Pending")
        )
        r7_restart_tests = [
            n for n in core_repr_tests
            if any(
                t in n.lower()
                for t in ("restart", "supervis", "recovers", "worker_death", "stuck")
            )
        ]
        r7_restart_pass = bool(r7_restart_tests) and all(
            core_repr_tests.get(n, {}).get("status") == "PASS" for n in r7_restart_tests
        )
        if r7_ok and r7_restart_pass:
            r7_status, r7_reason = "pass", None
        elif r7_ok:
            r7_status = "partial"
            r7_reason = "external deadline/queue checks pass; no worker-supervisor/restart test observed in gorca-core representation suite"
        else:
            r7_status, r7_reason = "fail", "R-7 deadline/expiry/bounded-queue checks failed"
    else:
        r7_ok = False
        r7_restart_tests = []
        r7_restart_pass = False
        r7_status, r7_reason = "fail", "GATE_R7 measurement missing"
    gates["R-7"] = {
        "title": "Fault/deadline, queued-job expiry, bounded channel, worker restart",
        **gate(
            r7_status,
            r7_reason,
            {
                "measurements": r7,
                "restart_related_tests": {
                    n: core_repr_tests.get(n) for n in r7_restart_tests
                },
                "external_conditions": {
                    "expired_reply_timeout": True,
                    "lookup_after_expiry_failed_timeout": True,
                    "retry_queued": True,
                    "queue_bounded": True,
                    "heavy_timeout_deadline_plus_slop": True,
                    "dead_worker_fails_closed": True,
                },
                "not_externally_measured": [
                    "process SIGSTOP/10x-slow/kill of the live worker task (no public fault-injection hook in gorca-core)",
                    "no core stall/missed focus/alerts during the fault (requires private-session/Reader instrumentation)",
                ],
                "log": steps["testkit_gates"]["log"],
            },
        ),
    }

    # ------------------------------------------------------------------ R-8 memory
    r8_ok_parts = bool(r8_store) and bool(r4)
    r8_status = "partial" if r8_ok_parts else "fail"
    gates["R-8"] = {
        "title": "Memory: field snapshot, 32 MiB cache, 96 MiB feature store, soak/off",
        **gate(
            r8_status,
            None
            if not r8_ok_parts
            else "field bytes, 32/96 MiB constants, small-cap accounting and core cache-eviction tests measured; full 96 MiB RSS peak/soak and ~2x rebuild peak (SF-4) are not measured here",
            {
                "field": r4,
                "store": r8_store,
                "core_cache_tests": {
                    n: core_repr_tests.get(n)
                    for n in core_repr_tests
                    if any(t in n for t in ("cache", "budget", "evict", "memory"))
                },
                "related_bytes_in_r9": r9.get("related_index_bytes") if r9 else None,
                "not_measured": [
                    "RSS during a 96 MiB related build and a rebuild while a warm index exists",
                    "long soak growth under repeated preview/related builds",
                    "SF-4 side-table/Building RAM accounting",
                ],
                "logs": [steps["testkit_gates"]["log"], steps["core_representation"]["log"]],
            },
        ),
    }

    # ------------------------------------------------------------------ quality + R-9
    steps["related_quality"] = run_step(
        "related_quality",
        ["cargo", "test"] + prof + ["-p", "gorca-core", "--test", "related_quality", "--", "--nocapture"],
        600,
    )
    quality_all, quality_lang = parse_quality_log(steps["related_quality"]["log"])
    quality_ok = (
        steps["related_quality"]["exit_code"] == 0
        and quality_all is not None
        and quality_all["hashed_p5"] >= 0.60
        and quality_all["hashed_mrr10"] + 1e-12 >= quality_all["lexical_mrr10"]
        and quality_all["hashed_p5"] + 1e-12 >= quality_all["lexical_p5"]
    )
    ru_p5 = quality_lang.get("ru", {}).get("hashed_p5")
    if r9 and profile == "release":
        r9_ok = (
            steps["testkit_gates"]["exit_code"] == 0
            and tk_tests.get("r9_related_scan_query_cold_and_encode", {}).get("status") == "PASS"
            and r9.get("scan_10k_p99_ms", 1e9) <= 1.0
            and r9.get("scan_100k_p99_ms", 1e9) <= 10.0
            and r9.get("warm_query_p99_ms", 1e9) <= 30.0
            and r9.get("cold_2k_p95_ms", 1e9) <= 400.0
            and r9.get("encode_text_p99_us", 1e9) <= 50.0
            and r9.get("deterministic") is True
            and quality_ok
        )
        r9_status = "pass" if r9_ok else "fail"
        r9_reason = None if r9_ok else "R-9 latency/determinism/quality threshold failed"
    elif r9 or quality_all:
        r9_ok = False
        r9_status = "partial"
        r9_reason = "debug profile: timing thresholds require release" if r9 else "related measurement missing"
    else:
        r9_ok = False
        r9_status, r9_reason = "fail", "GATE_R9 measurement missing"
    gates["R-9"] = {
        "title": "Related exact scan/query/cold/encode + quality gate",
        **gate(
            r9_status,
            r9_reason,
            {
                "related": r9,
                "quality_overall": quality_all,
                "quality_by_language": quality_lang,
                "per_language_disclosure": {
                    "ru_p5": ru_p5,
                    "ru_below_0_60": ru_p5 is not None and ru_p5 < 0.60,
                    "note": "overall P@5 gate passes; per-language ru P@5 is disclosed separately (known risk)",
                },
                "quality_test_exit": steps["related_quality"]["exit_code"],
                "gates": {
                    "scan_10k_p99_ms_le": 1.0,
                    "scan_100k_p99_ms_le": 10.0,
                    "warm_query_p99_ms_le": 30.0,
                    "cold_2k_p95_ms_le": 400.0,
                    "encode_text_p99_us_le": 50.0,
                    "quality_overall_p5_ge": 0.60,
                    "quality_overall_mrr_ge_lexical": True,
                },
                "logs": [steps["testkit_gates"]["log"], steps["related_quality"]["log"]],
            },
        ),
    }

    # ------------------------------------------------------------------ config schema 10
    steps["config"] = run_step(
        "config_tests",
        ["cargo", "test"] + prof + ["-p", "gorca-config"],
        900,
    )
    cfg_tests, cfg_summary, _ = log_info(steps["config"]["log"])
    cfg_cli = {}
    cfg_ok = (
        steps["config"]["exit_code"] == 0
        and cfg_summary is not None
        and cfg_summary["failed"] == 0
        and cfg_tests.get("schema9_migrates_to_schema10_stamp_only_preserving_comments_and_unknowns", {}).get("status") == "PASS"
        and cfg_tests.get(
            "every_settings_row_resolves_in_en_and_ru_with_flags_bounds_and_options", {}
        ).get("status") == "PASS"
        and core_repr_tests.get(
            "representation::tests::experimental_flags_respect_dependencies_and_safe_mode", {}
        ).get("status") == "PASS"
    )
    # CLI config check warnings (warnings do not have to exit zero; text is the contract).
    if bin_ok:
        rel_cfg = fxdir / "cfg-related-only.toml"
        rel_cfg.write_text("schema = 10\n[experimental]\nrelated = true\n", encoding="utf-8")
        sum_cfg = fxdir / "cfg-summaries.toml"
        sum_cfg.write_text(
            "schema = 10\n[experimental]\nrepresentation = false\nsummaries = true\nmap_surface = true\n",
            encoding="utf-8",
        )
        s_rel = run_step(
            "config_check_related_only",
            [str(gorca_bin), "config", "check", str(rel_cfg)],
            30,
        )
        s_sum = run_step(
            "config_check_summaries",
            [str(gorca_bin), "config", "check", str(sum_cfg)],
            30,
        )
        rel_out = Path(s_rel["log"]).read_text(encoding="utf-8", errors="replace")
        sum_out = Path(s_sum["log"]).read_text(encoding="utf-8", errors="replace")
        cfg_cli = {
            "related_only": {
                "exit_code": s_rel["exit_code"],
                "has_dependency_warning": "experimental.related has no effect without experimental.representation"
                in rel_out,
                "output_tail": rel_out[-400:],
            },
            "summaries_without_related": {
                "exit_code": s_sum["exit_code"],
                "has_dependency_warning": "experimental.summaries has no effect without experimental.related"
                in sum_out,
                "map_surface_accepted": "map_surface" not in sum_out or "unknown" not in sum_out.lower(),
                "output_tail": sum_out[-400:],
            },
        }
        cfg_ok = (
            cfg_ok
            and cfg_cli["related_only"]["has_dependency_warning"]
            and cfg_cli["summaries_without_related"]["has_dependency_warning"]
        )
    gates["config"] = {
        "title": "Schema 9 to 10 migration, off defaults, dependency/safe-mode",
        **gate(
            "pass" if cfg_ok else "fail",
            None if cfg_ok else "config migration/dependency warning/safe mode checks failed",
            {
                "config_summary": cfg_summary,
                "migration_tests": {
                    k: v for k, v in cfg_tests.items()
                    if any(t in k.lower() for t in ("schema", "migrat", "experimental", "safe"))
                },
                "cli_checks": cfg_cli,
                "safe_mode_core_test": core_repr_tests.get(
                    "representation::tests::experimental_flags_respect_dependencies_and_safe_mode"
                ),
                "logs": [steps["config"]["log"], steps["core_representation"]["log"]],
            },
        ),
    }

    # ------------------------------------------------------------------ R-10 private session / chooser
    preview_tests = {
        k: v for k, v in core_prev_tests.items()
        if any(t in k for t in ("coverage", "related", "preview", "private", "config", "learn"))
    }
    preview_ok = (
        steps["core_preview"]["exit_code"] == 0
        and core_prev_summary is not None
        and core_prev_summary["failed"] == 0
        and all(core_prev_tests.get(n, {}).get("status") == "PASS" for n in preview_tests)
    )
    r10_markers = find_markers(steps["representation_n2"]["log"], "GATE_R10 ")
    r10 = r10_markers[-1] if r10_markers else None
    r10_test = n2_tests.get(
        "r10_private_session_chooser_filter_paging_jumpto_speech_braille_flag_off", {}
    )
    n2_ok = (
        steps["representation_n2"]["exit_code"] == 0
        and n2_result is not None
        and n2_result.get("status") == "PASS"
        and r5_test.get("status") == "PASS"
        and r10_test.get("status") == "PASS"
        and r10 is not None
        and r10.get("filter_matched") == "Formula garden"
        and r10.get("page_down_advanced") is True
        and r10.get("braille_summary_delivered") is True
        and r10.get("braille_chooser_delivered") is True
        and r10.get("settings_unchanged") is True
        and r10.get("braille_reconfigured") is False
        and r10.get("canaries_absent") is True
        and r10.get("flag_off_preview_disabled") is True
        and r10.get("flag_off_counters_zero") is True
    )
    r10_status = "pass" if preview_ok and n2_ok else ("partial" if preview_ok or n2_ok else "fail")
    if r10_status == "pass":
        r10_reason = None
    elif preview_ok:
        r10_reason = "core preview integration tests pass; private-session N2 did not pass or was skipped"
    else:
        r10_reason = "preview integration tests or private-session N2 failed"
    gates["R-10"] = {
        "title": "Chooser/JumpTo/speech/braille, no setting changes, flag-off, xtask",
        **gate(
            r10_status,
            r10_reason,
            {
                "core_preview_summary": core_prev_summary,
                "core_preview_tests": preview_tests,
                "n2_result": str(n2_result_path) if n2_result_path.exists() else None,
                "n2_tests": n2_tests,
                "n2_status": n2_result.get("status") if n2_result else None,
                "n2_skip_reasons": n2_result.get("skip_reasons") if n2_result else None,
                "n2_log": steps["representation_n2"]["log"],
                "r5_test": r5_test,
                "r10_measurements": r10,
                "r10_test": r10_test,
                "logs": [steps["core_preview"]["log"]],
            },
        ),
    }

    # ------------------------------------------------------------------ xtask gates
    if args.skip_xtask:
        xtask_gates = {"skipped": True}
        xtask_ok = False
    else:
        xtask_gates = {}
        for name, sub in (("deps", "deps"), ("strings", "strings"), ("legacy", "legacy")):
            st = run_step(
                f"xtask_{name}",
                ["cargo", "run"] + prof + ["-p", "xtask", "--", sub],
                900,
            )
            xtask_gates[name] = st
        steps["xtask"] = xtask_gates
        xtask_ok = all(xtask_gates[n]["exit_code"] == 0 for n in ("deps", "strings", "legacy"))
    gates["xtask"] = {
        "title": "xtask deps/strings/legacy",
        **gate(
            "pass" if xtask_ok else "fail",
            None if xtask_ok else "xtask gate failed or skipped",
            {"steps": xtask_gates},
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
        "kind": "gorca-block060-representation-gates",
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
            "gorca_binary": str(gorca_bin),
        },
        "gates": gates,
        "steps": steps,
        "manual_checks": {
            "R-6_hot_path": {
                "status": "not_measured",
                "reason": "labelled-host key->speech A/B with background builds belongs to the perf-engineer run",
            },
            "R-10_live_gtk_daemon": {
                "status": "see_gate",
                "reason": "private-session integration uses the real Core + in-process AccessKit fixture app under tools/private-session.sh; a real GTK3/GTK4 daemon + key injection transcript is not part of this runner",
            },
            "R-8_full_96mib_rss": {
                "status": "not_measured",
                "reason": "requires a peak-RSS measurement of a full 96 MiB related build/rebuild; small-cap store logic and constants are measured",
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
