"""Shared statistics and environment capture for the braille perf harness.

Percentiles use linear interpolation between order statistics (the numpy
default); raw samples are always kept in the JSON report so a reader can
recompute any summary or inspect outliers.
"""

from __future__ import annotations

import json
import math
import os
import platform
import subprocess
import time


def percentile(samples: list[float], p: float) -> float | None:
    if not samples:
        return None
    ordered = sorted(samples)
    if len(ordered) == 1:
        return ordered[0]
    rank = (len(ordered) - 1) * p / 100.0
    lo = math.floor(rank)
    hi = math.ceil(rank)
    if lo == hi:
        return ordered[lo]
    frac = rank - lo
    return ordered[lo] + (ordered[hi] - ordered[lo]) * frac


def summarize(samples: list[float]) -> dict[str, float | int | None]:
    if not samples:
        return {
            "n": 0,
            "mean": None,
            "p50": None,
            "p95": None,
            "p99": None,
            "max": None,
            "min": None,
        }
    return {
        "n": len(samples),
        "mean": round(sum(samples) / len(samples), 4),
        "p50": round(percentile(samples, 50), 4),
        "p95": round(percentile(samples, 95), 4),
        "p99": round(percentile(samples, 99), 4),
        "max": round(max(samples), 4),
        "min": round(min(samples), 4),
    }


def _read(path: str) -> str | None:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.read().strip()
    except OSError:
        return None


def _cmd(args: list[str]) -> str | None:
    try:
        proc = subprocess.run(
            args,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=3,
            check=False,
        )
        if proc.returncode == 0:
            return proc.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def governors() -> dict[str, str]:
    out = {}
    base = "/sys/devices/system/cpu"
    for name in ("cpu0", "cpu8"):
        value = _read(f"{base}/{name}/cpufreq/scaling_governor")
        if value is not None:
            out[name] = value
    if not out:
        # Fall back to the first present CPU directory.
        try:
            for entry in sorted(os.listdir(base)):
                if entry.startswith("cpu") and entry[3:].isdigit():
                    value = _read(f"{base}/{entry}/cpufreq/scaling_governor")
                    if value is not None:
                        out[entry] = value
                    break
        except OSError:
            pass
    return out


def environment(profile: str, binary: str | None = None) -> dict:
    info = {
        "time": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "kernel": platform.release(),
        "uname": platform.uname()._asdict(),
        "nproc": os.cpu_count(),
        "loadavg": list(os.getloadavg()),
        "governors": governors(),
        "cargo_profile": profile,
        "binary": binary,
        "mem": _read("/proc/meminfo"),
        "pressure_cpu": _read("/proc/pressure/cpu"),
        "pressure_memory": _read("/proc/pressure/memory"),
        "git_head": _cmd(["git", "rev-parse", "HEAD"]),
        "git_status_short": _cmd(["git", "status", "--short"]),
        "gorca_braille_helper": os.environ.get("GORCA_BRAILLE_HELPER"),
        "quiet_host_script": None,
        "quiet_host_note": (
            "bench/b1/quiet-host.sh is not present in this checkout; measurements were "
            "taken on the shared host with the live desktop running (conditions recorded "
            "above: loadavg, governors, pressure)."
        ),
    }
    for candidate in (
        "bench/b1/quiet-host.sh",
        "bench/quiet-host.sh",
        "tools/quiet-host.sh",
    ):
        if os.path.exists(candidate):
            info["quiet_host_script"] = candidate
    return info


def write_report(out_dir: str, name: str, payload: dict) -> str:
    os.makedirs(out_dir, exist_ok=True)
    stamp = time.strftime("%Y%m%dT%H%M%S")
    base = os.path.join(out_dir, f"{name}-{stamp}.json")
    path = base
    suffix = 1
    # Never overwrite an existing result file (keeps failing runs).
    while os.path.exists(path):
        path = base[:-5] + f"-{suffix}.json"
        suffix += 1
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(payload, handle, indent=2, sort_keys=True)
        handle.write("\n")
    return path
