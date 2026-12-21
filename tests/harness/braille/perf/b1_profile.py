#!/usr/bin/python3
"""One-pass decomposition of the B1 focus/caret latencies (ADR-0009 §14.5).

Runs the same private-session rig as daemon_perf.py (direct helper, no proxy)
with temporary gorca-rt::stage marks enabled by GORCA_B1_TRACE=1.  The daemon
dumps its stage ring to GORCA_B1_TRACE_OUT on clean SIGTERM shutdown.  This
script correlates per-sample stimulus emit (fakeapp t_emit_ns), stage marks,
and vr peer frame timestamps into stage deltas.

The temporary marks are compiled into the daemon only for this profiling pass;
without GORCA_B1_TRACE=1 the code behaves identically and the trace file is
not written.
"""

from __future__ import annotations

import argparse
import bisect
import json
import os
import sys
import time
from collections import defaultdict
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
BRAILLE_HARNESS = HERE.parent
REPO_ROOT = BRAILLE_HARNESS.parents[2]
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
if str(BRAILLE_HARNESS) not in sys.path:
    sys.path.insert(0, str(BRAILLE_HARNESS))

from perf_stats import environment, summarize, write_report  # noqa: E402
from daemon_perf import Rig, RigError, _wait_matching_frame  # noqa: E402

# Temporary stage ids written by the profiling instrumentation.
STAGE_NAMES = {
    100: "R_STATE_FOCUS",
    101: "R_FOCUS_MEMBER",
    102: "R_CARET",
    110: "APPDB_FOCUS",
    111: "APPDB_CARET",
    120: "READER_IN_FOCUS",
    121: "READER_IN_CARET",
    122: "READER_IN_TIMER",
    130: "READER_COMMIT",
    131: "READER_HANDLED",
    140: "OUT_SHOW",
    150: "SERVICE_SHOW",
    151: "DRIVER_HANDLE_SHOW",
    152: "SEND_BEFORE",
    153: "SEND_AFTER",
    154: "SHOWN_RECV",
}

STAGE_LABELS = [
    ("stimulus_to_dbus_recv", "stimulus emit -> drain receives event"),
    ("dbus_recv_to_app_route", "drain -> app actor routes to Reader"),
    ("app_route_to_reader_recv", "Reader inbox wait (app route -> Reader receive)"),
    ("reader_hold_to_reprocess", "Reader settle/coalesce hold (receive -> timer/reprocess)"),
    ("reader_to_presentation_commit", "Reader handling/presentation build (reprocess -> commit)"),
    ("presentation_commit_to_brailleout_push", "commit -> BrailleService mailbox push"),
    ("brailleout_push_to_driver_pickup", "BrailleService mailbox -> driver pickup"),
    ("driver_pickup_to_show_send_start", "driver handle_show -> send_show encode start"),
    ("show_encode_and_pipe_write", "Show encode + helper stdin write"),
    ("helper_show_to_shown_ack_received", "helper Show -> daemon receives Shown ack"),
    ("shown_ack_to_vr_dots", "Shown ack receipt -> brltty/vr frame timestamp"),
]


class TraceIndex:
    def __init__(self, trace: list[tuple[int, int, int]]) -> None:
        self.trace = sorted(trace, key=lambda r: r[2])
        self.by_stage: dict[int, list[tuple[int, int]]] = defaultdict(list)
        for stage, tag, ns in self.trace:
            self.by_stage[stage].append((ns, tag))
        self.times: dict[int, list[int]] = {
            stage: [ns for ns, _ in rows] for stage, rows in self.by_stage.items()
        }

    def first_after(self, stage: int, t0: int, window_ns: int = 50_000_000) -> tuple[int, int] | None:
        rows = self.by_stage.get(stage)
        if not rows:
            return None
        i = bisect.bisect_left(self.times[stage], t0)
        if i < len(rows) and rows[i][0] <= t0 + window_ns:
            return rows[i]
        return None

    def first_any(self, stages: tuple[int, ...], t0: int, window_ns: int = 50_000_000) -> tuple[int, int, int] | None:
        best = None
        for stage in stages:
            hit = self.first_after(stage, t0, window_ns)
            if hit is not None and (best is None or hit[0] < best[2]):
                best = (stage, hit[1], hit[0])
        return best

    def last_before(self, stage: int, t1: int, tmin: int) -> tuple[int, int] | None:
        rows = self.by_stage.get(stage)
        if not rows:
            return None
        i = bisect.bisect_right(self.times[stage], t1) - 1
        while i >= 0:
            ns, tag = rows[i]
            if ns < tmin:
                return None
            return (ns, tag)
        return None

    def tag_time(self, stage: int, tag: int, after: int, window_ns: int = 20_000_000) -> int | None:
        rows = self.by_stage.get(stage)
        if not rows:
            return None
        i = bisect.bisect_left(self.times[stage], after)
        while i < len(rows):
            ns, row_tag = rows[i]
            if ns > after + window_ns:
                break
            if row_tag == tag:
                return ns
            i += 1
        return None


def parse_trace(path: str) -> list[tuple[int, int, int]]:
    out: list[tuple[int, int, int]] = []
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            parts = line.rstrip("\n").split("\t")
            if len(parts) != 3:
                continue
            try:
                out.append((int(parts[0]), int(parts[1]), int(parts[2])))
            except ValueError:
                continue
    out.sort(key=lambda r: r[2])
    return out


def focus_ns(rig: Rig, node: str) -> int:
    assert rig.app is not None
    reply = rig.app.cmd({"cmd": "focus", "node": node})
    rig._last_focus = node
    return int(reply.get("t_emit_ns", 0)) or time.monotonic_ns()


def caret_ns(rig: Rig, node: str, offset: int) -> int:
    assert rig.app is not None
    reply = rig.app.cmd({"cmd": "caret", "node": node, "offset": offset})
    return int(reply.get("t_emit_ns", 0)) or time.monotonic_ns()


def scenario_focus_profile(rig: Rig, *, iterations: int) -> dict[str, Any]:
    assert rig.app is not None and rig.peer is not None
    nodes = ["name", "email", "Subscribe", "Submit", "Cancel"]
    if rig._last_focus in nodes:
        idx = (nodes.index(rig._last_focus) + 1) % len(nodes)
        nodes = nodes[idx:] + nodes[:idx]
    expected: dict[str, tuple[int, ...]] = {}
    for node in nodes:
        for _attempt in range(3):
            seq = rig.peer.frame_count()
            focus_ns(rig, node)
            frame = rig.peer.wait_for_frame(timeout=0.6, after_seq=seq)
            if frame is not None:
                expected[node] = tuple(frame.cells)
                break
        if node not in expected:
            raise RigError(f"calibration focus {node!r} produced no frame")
    samples: list[dict[str, Any]] = []
    missing = 0
    mismatch = 0
    for i in range(iterations):
        node = nodes[(i + 1) % len(nodes)]
        seq = rig.peer.frame_count()
        t_emit = focus_ns(rig, node)
        frame = _wait_matching_frame(rig.peer, expected[node], after_seq=seq, timeout=0.75)
        if frame is None:
            missing += 1
            frame = rig.peer.wait_for_frame(timeout=0.1, after_seq=seq)
            if frame is None:
                continue
            mismatch += 1
        samples.append(
            {
                "i": i,
                "node": node,
                "t_emit_ns": t_emit,
                "t_frame_ns": int(round(frame.timestamp * 1e9)),
            }
        )
    return {"kind": "focus", "samples": samples, "missing": missing, "mismatch": mismatch}


def scenario_caret_profile(rig: Rig, *, iterations: int) -> dict[str, Any]:
    assert rig.app is not None and rig.peer is not None
    try:
        rig.app.cmd({"cmd": "activate", "node": "Text Form", "focus": "name"})
        rig._last_focus = "name"
    except RigError:
        pass
    time.sleep(0.2)
    focus_ns(rig, "name")
    time.sleep(0.2)
    offsets = list(range(1, 11)) + [0]
    expected: dict[int, tuple[int, ...]] = {}
    for off in offsets:
        for _attempt in range(3):
            seq = rig.peer.frame_count()
            caret_ns(rig, "name", off)
            frame = rig.peer.wait_for_frame(timeout=0.6, after_seq=seq)
            if frame is not None:
                expected[off] = tuple(frame.cells)
                break
        if off not in expected:
            raise RigError(f"calibration caret {off} produced no frame")
    samples: list[dict[str, Any]] = []
    missing = 0
    mismatch = 0
    for i in range(iterations):
        off = offsets[i % len(offsets)]
        seq = rig.peer.frame_count()
        t_emit = caret_ns(rig, "name", off)
        frame = _wait_matching_frame(rig.peer, expected[off], after_seq=seq, timeout=0.75)
        if frame is None:
            missing += 1
            frame = rig.peer.wait_for_frame(timeout=0.1, after_seq=seq)
            if frame is None:
                continue
            mismatch += 1
        samples.append(
            {
                "i": i,
                "offset": off,
                "t_emit_ns": t_emit,
                "t_frame_ns": int(round(frame.timestamp * 1e9)),
            }
        )
    return {"kind": "caret", "samples": samples, "missing": missing, "mismatch": mismatch}


def correlate(samples: list[dict[str, Any]], trace: list[tuple[int, int, int]], kind: str) -> dict[str, Any]:
    idx = TraceIndex(trace)
    stage_values: dict[str, list[float]] = {name: [] for name, _ in STAGE_LABELS}
    extra_values: dict[str, list[float]] = {
        "reader_commit_to_effect": [],
        "effect_to_brailleout_push": [],
        "helper_write_to_vr_dots": [],
        "reader_handled_after_commit": [],
    }
    total_ms: list[float] = []
    missing_reasons: dict[str, int] = defaultdict(int)
    matched: list[dict[str, Any]] = []
    duplicate_events: list[int] = []
    timers_per_sample: list[int] = []

    r_stages = (100, 101) if kind == "focus" else (102,)
    app_stage = 110 if kind == "focus" else 111
    reader_in = 120 if kind == "focus" else 121

    for sample in samples:
        t_emit = int(sample["t_emit_ns"])
        t_frame = int(sample["t_frame_ns"])
        r_hit = idx.first_any(r_stages, t_emit)
        if r_hit is None:
            missing_reasons["dbus_recv"] += 1
            continue
        r_stage, _r_tag, r_ns = r_hit
        f_hit = idx.first_after(app_stage, r_ns)
        if f_hit is None:
            missing_reasons["app_route"] += 1
            continue
        f_ns = f_hit[0]
        m0_hit = idx.first_after(reader_in, f_ns)
        if m0_hit is None:
            missing_reasons["reader_recv"] += 1
            continue
        m0_ns = m0_hit[0]
        # Latest Show written to the helper before the matching vr frame.
        x_rows = idx.by_stage.get(153, [])
        xi = bisect.bisect_right(idx.times.get(153, []), t_frame) - 1
        if xi < 0 or x_rows[xi][0] < t_emit:
            missing_reasons["show_x"] += 1
            continue
        x_ns, pres_id = x_rows[xi]
        p_ns = idx.tag_time(130, pres_id, m0_ns)
        e_ns = idx.tag_time(140, pres_id, m0_ns)
        b_ns = idx.tag_time(150, pres_id, m0_ns)
        d_ns = idx.tag_time(151, pres_id, m0_ns)
        w_ns = idx.tag_time(152, pres_id, m0_ns)
        k_ns = idx.tag_time(154, pres_id, p_ns if p_ns is not None else t_emit)
        if None in (p_ns, e_ns, b_ns, d_ns, w_ns, x_ns, k_ns):
            missing_reasons[f"marks_show_{pres_id}"] += 1
            continue
        assert p_ns is not None and e_ns is not None and b_ns is not None
        assert d_ns is not None and w_ns is not None and x_ns is not None and k_ns is not None
        # Reprocessing message (timer) that led to this presentation; if the focus path
        # presented synchronously (no hold), the initial receive is the reprocess boundary.
        timer_rows = idx.by_stage.get(122, [])
        ti = bisect.bisect_right(idx.times.get(122, []), p_ns) - 1
        m1_ns = m0_ns
        timers = 0
        if ti >= 0 and timer_rows[ti][0] >= m0_ns:
            m1_ns = timer_rows[ti][0]
            timers = 1
        # Count relevant recv/reader messages for this stimulus up to the frame.
        r_count = sum(
            1 for s, _t, ns in idx.trace if s in r_stages and t_emit <= ns <= t_frame
        )
        duplicate_events.append(r_count)
        timers_per_sample.append(timers)
        h_ns = idx.tag_time(131, 0, p_ns, window_ns=5_000_000)
        bounds = {
            "stimulus": t_emit,
            "dbus_recv": r_ns,
            "app_route": f_ns,
            "reader_recv": m0_ns,
            "reprocess": m1_ns,
            "commit": p_ns,
            "effect": e_ns,
            "brailleout_push": b_ns,
            "driver_pickup": d_ns,
            "send_start": w_ns,
            "pipe_write_done": x_ns,
            "shown_ack": k_ns,
            "vr_dots": t_frame,
        }
        ordered = [
            ("stimulus_to_dbus_recv", "stimulus", "dbus_recv"),
            ("dbus_recv_to_app_route", "dbus_recv", "app_route"),
            ("app_route_to_reader_recv", "app_route", "reader_recv"),
            ("reader_hold_to_reprocess", "reader_recv", "reprocess"),
            ("reader_to_presentation_commit", "reprocess", "commit"),
            ("presentation_commit_to_brailleout_push", "commit", "brailleout_push"),
            ("brailleout_push_to_driver_pickup", "brailleout_push", "driver_pickup"),
            ("driver_pickup_to_show_send_start", "driver_pickup", "send_start"),
            ("show_encode_and_pipe_write", "send_start", "pipe_write_done"),
            ("helper_show_to_shown_ack_received", "pipe_write_done", "shown_ack"),
            ("shown_ack_to_vr_dots", "shown_ack", "vr_dots"),
        ]
        for name, a, b in ordered:
            stage_values[name].append((bounds[b] - bounds[a]) / 1e6)
        total_ms.append((t_frame - t_emit) / 1e6)
        extra_values["reader_commit_to_effect"].append((e_ns - p_ns) / 1e6)
        extra_values["effect_to_brailleout_push"].append((b_ns - e_ns) / 1e6)
        extra_values["helper_write_to_vr_dots"].append((t_frame - x_ns) / 1e6)
        if h_ns is not None:
            extra_values["reader_handled_after_commit"].append((h_ns - p_ns) / 1e6)
        matched.append(
            {
                "i": sample["i"],
                "present_id": pres_id,
                "r_stage": STAGE_NAMES.get(r_stage, str(r_stage)),
                "duplicate_recv_events": r_count,
                "timers": timers,
                **{k: (v - t_emit) / 1e6 for k, v in bounds.items() if k != "stimulus"},
            }
        )

    stages = {
        name: {"description": desc, "summary": summarize(stage_values[name])}
        for name, desc in STAGE_LABELS
    }
    return {
        "n_matched": len(matched),
        "n_samples": len(samples),
        "missing_reasons": dict(missing_reasons),
        "stage_order": [name for name, _ in STAGE_LABELS],
        "stages": stages,
        "total_stimulus_to_vr_ms": summarize(total_ms),
        "extra": {name: summarize(vals) for name, vals in extra_values.items()},
        "duplicate_recv_events": summarize([float(x) for x in duplicate_events]),
        "timers_per_sample": summarize([float(x) for x in timers_per_sample]),
        "raw": {
            "stage_ms": stage_values,
            "total_ms": total_ms,
            "extra_ms": extra_values,
            "duplicate_recv_events": duplicate_events,
            "timers_per_sample": timers_per_sample,
            "matched": matched,
        },
    }


def save_unique(out_dir: str, name: str, text: str) -> str:
    os.makedirs(out_dir, exist_ok=True)
    stamp = time.strftime("%Y%m%dT%H%M%S")
    base = os.path.join(out_dir, f"{name}-{stamp}.tsv")
    path = base
    suffix = 1
    while os.path.exists(path):
        path = base[:-4] + f"-{suffix}.tsv"
        suffix += 1
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(text)
    return path


def run_one(
    *,
    kind: str,
    gorca_binary: str,
    helper_binary: str,
    root: str,
    out_dir: str,
    iterations: int,
    label: str,
) -> dict[str, Any]:
    scenario = "form" if kind == "focus" else "text"
    rig = Rig(
        root=root,
        name=f"b1prof-{kind}",
        gorca_binary=gorca_binary,
        helper_binary=helper_binary,
        scenario=scenario,
        use_keyboard=False,
        use_proxy=False,
    )
    env_meta = environment("release", gorca_binary)
    env_meta["helper_binary"] = helper_binary
    env_meta["instrumentation"] = (
        "temporary gorca-rt::stage marks enabled by GORCA_B1_TRACE=1; "
        "sources restored after this pass"
    )
    data: dict[str, Any] = {}
    try:
        if kind == "focus":
            data = scenario_focus_profile(rig, iterations=iterations)
        else:
            data = scenario_caret_profile(rig, iterations=iterations)
        time.sleep(0.1)
    finally:
        rig.stop()
    trace_path = rig.b1_trace_path
    trace_text = ""
    try:
        with open(trace_path, "r", encoding="utf-8") as handle:
            trace_text = handle.read()
    except OSError as exc:
        raise RigError(f"trace file {trace_path} unavailable: {exc}") from exc
    trace_copy = save_unique(out_dir, f"b1-decomposition-{kind}-trace-{label}", trace_text)
    trace = parse_trace(trace_path)
    analysis = correlate(data["samples"], trace, kind)
    payload = {
        "kind": kind,
        "label": label,
        "environment": env_meta,
        "scenario": {
            "iterations_requested": iterations,
            "missing": data["missing"],
            "mismatch": data["mismatch"],
        },
        "analysis": analysis,
        "raw_trace_path": trace_copy,
        "raw_trace_records": len(trace),
        "raw_samples": data["samples"],
    }
    return payload


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kind", choices=("focus", "caret", "both"), default="both")
    parser.add_argument("--gorca", required=True)
    parser.add_argument("--helper", required=True)
    parser.add_argument("--iterations", type=int, default=200)
    parser.add_argument("--out", default=str(REPO_ROOT / "docs" / "reports"))
    parser.add_argument("--label", default="b1-decomposition")
    parser.add_argument("--in-ns", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if not args.in_ns and os.environ.get("GORCA_BRAILLE_NS") != "1":
        wrapper = BRAILLE_HARNESS / "bin" / "braille-ns.sh"
        python = "/usr/bin/python3" if os.path.exists("/usr/bin/python3") else sys.executable
        inner = [
            python,
            str(Path(__file__).resolve()),
            "--in-ns",
            "--kind",
            args.kind,
            "--gorca",
            str(Path(args.gorca).expanduser().resolve()),
            "--helper",
            str(Path(args.helper).expanduser().resolve()),
            "--iterations",
            str(args.iterations),
            "--out",
            str(Path(args.out).expanduser().resolve()),
            "--label",
            args.label,
        ]
        os.execv(str(wrapper), [str(wrapper), *inner])
        return 2
    root = os.environ.get("GORCA_BRAILLE_ROOT", "")
    os.environ["GORCA_B1_TRACE"] = "1"
    kinds = ["focus", "caret"] if args.kind == "both" else [args.kind]
    failed = False
    for kind in kinds:
        try:
            payload = run_one(
                kind=kind,
                gorca_binary=args.gorca,
                helper_binary=args.helper,
                root=root,
                out_dir=args.out,
                iterations=args.iterations,
                label=args.label,
            )
            report = os.path.join(args.out, f"b1-decomposition-{kind}-{args.label}.json")
            # write_report uses a unique timestamped name and never overwrites.
            path = write_report(
                args.out,
                f"b1-decomposition-{kind}-{args.label}",
                payload,
            )
            print(
                f"REPORT {kind} {path} total={payload['analysis']['total_stimulus_to_vr_ms']}",
                flush=True,
            )
            for name in payload["analysis"]["stage_order"]:
                st = payload["analysis"]["stages"][name]["summary"]
                print(
                    f"STAGE {kind} {name} p50={st['p50']} p99={st['p99']} max={st['max']} n={st['n']}",
                    flush=True,
                )
            print(
                f"EXTRA {kind} " + json.dumps(payload["analysis"]["extra"], sort_keys=True),
                flush=True,
            )
        except Exception as exc:  # noqa: BLE001
            failed = True
            print(f"FAIL {kind}: {type(exc).__name__}: {exc}", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
