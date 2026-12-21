#!/usr/bin/python3
"""M19-10 (ADR-0014 section 12) disabled-mode overhead A/B and process check.

Runs interleaved release runs with ``sources.accesskit = false`` (baseline) and
``sources.accesskit = true`` in fresh private AT-SPI sessions, measures the
focus event -> first SSIP SPEAK latency (200 samples per arm per round), and
inspects the live daemon process while each arm runs.

The AccessKit connector is a supervised Tokio task (no dedicated OS thread even
when enabled).  The disabled arm is checked for: no configured or default
AccessKit socket file, no Unix listener inode in /proc/<pid>/net/unix, no
socket fd, no thread whose name mentions AccessKit, and the same OS thread
inventory as the enabled arm.  The enabled arm is checked for a live 0600
listener socket and listener fd.

Nothing here touches the live desktop/buses/speech; every run starts its own
isolated session from tests/harness/run-isolated.sh --hold and kills only its
own recorded child PIDs.  Results are written with the shared perf writer
(unique timestamped filename, never overwritten); raw samples are retained.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]
BRAILLE_PERF = REPO_ROOT / "tests" / "harness" / "braille" / "perf"
if str(BRAILLE_PERF) not in sys.path:
    sys.path.insert(0, str(BRAILLE_PERF))

from daemon_perf import IsolatedSession, JsonProc, RigError, SsipServer  # noqa: E402
from perf_stats import environment, summarize, write_report  # noqa: E402

PYTHON = "/usr/bin/python3" if os.path.exists("/usr/bin/python3") else sys.executable
DEFAULT_SOCKET_RE = re.compile(r"\s(\d+)\s+(/.*)$")
QUIET_AFTER_SPEAK_S = 0.035
SPEAK_TIMEOUT_S = 1.0


def _read(path: str) -> str:
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def _loadavg() -> list[float]:
    return list(os.getloadavg())


def _governor() -> str:
    text = _read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").strip()
    return text or "unknown"


def _proc_process_check(pid: int, socket_path: str, default_socket: str) -> dict[str, Any]:
    """Inspect a live daemon: sockets/fds and OS thread inventory."""
    socket_exists = os.path.exists(socket_path)
    socket_is_socket = False
    socket_mode = None
    if socket_exists:
        try:
            st = os.lstat(socket_path)
            socket_is_socket = stat.S_ISSOCK(st.st_mode)
            socket_mode = oct(stat.S_IMODE(st.st_mode))
        except OSError:
            pass
    default_socket_exists = os.path.exists(default_socket)

    unix_lines = _read(f"/proc/{pid}/net/unix").splitlines()
    matching_unix = [
        line
        for line in unix_lines
        if socket_path in line or default_socket in line or "accesskit" in line.lower()
    ]
    listener_inodes: set[str] = set()
    for line in matching_unix:
        m = DEFAULT_SOCKET_RE.search(line)
        if m:
            listener_inodes.add(m.group(1))

    fds: list[str] = []
    fd_socket_refs: list[str] = []
    fd_dir = f"/proc/{pid}/fd"
    try:
        for name in sorted(os.listdir(fd_dir), key=lambda x: int(x) if x.isdigit() else x):
            try:
                target = os.readlink(os.path.join(fd_dir, name))
            except OSError:
                continue
            fds.append(target)
            if target.startswith("socket:[") and target.endswith("]"):
                inode = target[len("socket:[") : -1]
                if inode in listener_inodes:
                    fd_socket_refs.append(f"{name}->{target}")
    except OSError:
        pass

    threads: list[str] = []
    children: list[dict[str, Any]] = []
    try:
        for tid in sorted(os.listdir(f"/proc/{pid}/task"), key=lambda x: int(x) if x.isdigit() else x):
            comm = _read(f"/proc/{pid}/task/{tid}/comm").strip()
            threads.append(comm)
            try:
                for cpid_s in _read(f"/proc/{pid}/task/{tid}/children").split():
                    try:
                        cpid = int(cpid_s)
                        cmdline = Path(f"/proc/{cpid}/cmdline").read_bytes().split(b"\0")
                        argv0 = cmdline[0].decode("utf-8", "replace") if cmdline else ""
                    except (OSError, ValueError):
                        argv0 = ""
                    children.append({"pid": cpid, "argv0": argv0})
            except OSError:
                pass
    except OSError:
        pass
    thread_counts = dict(sorted(Counter(threads).items()))
    return {
        "pid": pid,
        "configured_socket": socket_path,
        "configured_socket_exists": socket_exists,
        "configured_socket_is_socket": socket_is_socket,
        "configured_socket_mode": socket_mode,
        "default_socket": default_socket,
        "default_socket_exists": default_socket_exists,
        "unix_table_matching_lines": matching_unix,
        "listener_inodes": sorted(listener_inodes),
        "fd_count": len(fds),
        "fd_socket_refs": fd_socket_refs,
        "thread_count": len(threads),
        "thread_names": thread_counts,
        "accesskit_thread_names": [t for t in threads if "accesskit" in t.lower()],
        "children": children,
    }


def _wait_speak_for_node(
    ssip: SsipServer, mark: int, node: str, timeout: float = SPEAK_TIMEOUT_S
) -> tuple[float, str, int] | None:
    """Wait for the first SPEAK since mark whose text names ``node``.

    Returns (timestamp_s, text, nonmatching_count) or None.  The timestamp is
    recorded by the SSIP server when the SPEAK body terminator arrives, so
    polling latency does not enter the measurement.
    """
    wanted = node.lower()
    deadline = time.monotonic() + timeout
    stray = 0
    while True:
        events = ssip.speak_events_since(mark)
        taken_until = 0
        for t, text in events:
            if wanted in text.lower():
                return t, text, stray
            stray += 1
            taken_until += 1
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.0002)


class ArmRun:
    """One fresh private session with one Release daemon and one fakeapp."""

    def __init__(
        self,
        *,
        gorca_binary: str,
        arm: str,
        accesskit: bool,
        round_index: int,
        samples: int,
    ) -> None:
        self.gorca_binary = gorca_binary
        self.arm = arm
        self.accesskit = accesskit
        self.round_index = round_index
        self.samples = samples
        self.session: IsolatedSession | None = None
        self.run_dir: str | None = None
        self.ssip: SsipServer | None = None
        self.app: JsonProc | None = None
        self.daemon: subprocess.Popen[bytes] | None = None
        self._daemon_log = None
        self._log_path: str | None = None
        self.socket_path: str | None = None
        self.default_socket: str | None = None
        self.result: dict[str, Any] = {}

    def _start_daemon(self, env: dict[str, str]) -> None:
        assert self.run_dir is not None and self.session is not None and self.ssip is not None
        assert self.socket_path is not None
        config_path = os.path.join(self.run_dir, "gorca.toml")
        state_dir = os.path.join(self.run_dir, "state")
        os.makedirs(state_dir, exist_ok=True)
        with open(config_path, "w", encoding="utf-8") as fh:
            fh.write("schema = 9\n")
            fh.write("[braille]\n")
            fh.write("enabled = false\n")
            fh.write("[sources]\n")
            fh.write(f"accesskit = {'true' if self.accesskit else 'false'}\n")
            fh.write(f'accesskit_socket = "{self.socket_path}"\n')
            fh.write('prefer = "atspi"\n')
        args = [
            self.gorca_binary,
            "--speech=ssip",
            f"--ssip-socket={self.ssip.path}",
            f"--a11y-address={self.session.raw_env['AT_SPI_BUS_ADDRESS']}",
            f"--session-address={self.session.raw_env['DBUS_SESSION_BUS_ADDRESS']}",
            f"--config={config_path}",
            f"--state-dir={state_dir}",
            "--no-probe",
            "--no-pointer",
            "--no-keyboard",
            "--ext-dir=",
            "--topology=single",
        ]
        self._log_path = os.path.join(self.run_dir, "daemon.log")
        self._daemon_log = open(self._log_path, "wb")
        self.daemon = subprocess.Popen(
            args,
            stdin=subprocess.DEVNULL,
            stdout=self._daemon_log,
            stderr=subprocess.STDOUT,
            env=env,
            start_new_session=True,
        )

    def run(self) -> dict[str, Any]:
        started = time.monotonic()
        self.result = {
            "arm": self.arm,
            "accesskit": self.accesskit,
            "round": self.round_index,
            "samples": self.samples,
            "load_before": _loadavg(),
            "governor_before": _governor(),
        }
        try:
            self.session = IsolatedSession()
            assert self.session.root is not None
            self.run_dir = tempfile.mkdtemp(
                prefix=f"m19-10-{self.arm}-", dir=self.session.root
            )
            self.socket_path = os.path.join(
                self.session.root, f"ak-{self.arm}-r{self.round_index}.sock"
            )
            self.default_socket = os.path.join(
                self.session.env["XDG_RUNTIME_DIR"], "gorca", "accesskit.sock"
            )
            env = dict(self.session.env)
            env.update({"RUST_LOG": "warn", "RUST_BACKTRACE": "1"})
            self.ssip = SsipServer(os.path.join(self.run_dir, "ssip.sock"))
            self.app = JsonProc(
                "fakeapp.py",
                ["--scenario", "form", "--name", f"m19-10-{self.arm}"],
                env,
                os.path.join(self.run_dir, "fakeapp.log"),
            )
            self._start_daemon(env)
            assert self.daemon is not None and self.app is not None and self.ssip is not None
            pid = self.daemon.pid
            self.result["daemon_pid"] = pid
            self.result["daemon_log"] = self._log_path
            self.result["socket_path"] = self.socket_path

            # Warmup: alternate focus until the daemon speaks the focused node.
            deadline = time.monotonic() + 25.0
            last_node: str | None = None
            warmed = False
            attempts = 0
            while time.monotonic() < deadline:
                if self.daemon.poll() is not None:
                    tail = "\n".join(
                        _read(self._log_path).splitlines()[-25:]
                    )
                    raise RigError(
                        f"{self.arm}: daemon exited early ({self.daemon.returncode}): {tail}"
                    )
                node = "name" if last_node != "name" else "email"
                mark = self.ssip.mark()
                self.app.cmd({"cmd": "focus", "node": node})
                last_node = node
                attempts += 1
                if _wait_speak_for_node(self.ssip, mark, node, timeout=0.25):
                    warmed = True
                    break
                time.sleep(0.05)
            if not warmed:
                raise RigError(f"{self.arm}: daemon never spoke a focus event")
            self.result["warmup_attempts"] = attempts
            time.sleep(0.35)  # drain any startup/duplicate speech

            # Process check while the warmed daemon is running.
            self.result["process_check"] = _proc_process_check(
                pid, self.socket_path, self.default_socket
            )

            # Measurement: forced alternating focus, isolated (>20 ms apart) pacing.
            latencies: list[float] = []
            missing = 0
            mismatches = 0
            stray = 0
            for i in range(self.samples):
                node = "name" if last_node != "name" else "email"
                mark = self.ssip.mark()
                reply = self.app.cmd({"cmd": "focus", "node": node})
                t_emit_ns = int(reply.get("t_emit_ns", 0))
                if t_emit_ns <= 0:
                    missing += 1
                    last_node = node
                    time.sleep(QUIET_AFTER_SPEAK_S)
                    continue
                hit = _wait_speak_for_node(self.ssip, mark, node, timeout=SPEAK_TIMEOUT_S)
                if hit is None:
                    missing += 1
                else:
                    t_speak, _text, extra = hit
                    stray += extra
                    latencies.append((t_speak * 1e9 - t_emit_ns) / 1e6)
                last_node = node
                time.sleep(QUIET_AFTER_SPEAK_S)

            self.result.update(
                {
                    "latencies_ms": latencies,
                    "summary": summarize(latencies),
                    "missing": missing,
                    "mismatches": mismatches,
                    "stray_speaks": stray,
                    "load_after": _loadavg(),
                    "governor_after": _governor(),
                }
            )
            # Final process check to catch any late listener/task creation.
            if self.daemon.poll() is None:
                self.result["process_check_after"] = _proc_process_check(
                    pid, self.socket_path, self.default_socket
                )
            self.result["alive_end"] = self.daemon.poll() is None
        except Exception as exc:  # noqa: BLE001
            self.result["error"] = f"{type(exc).__name__}: {exc}"
            self.result["load_after"] = _loadavg()
            self.result["alive_end"] = bool(self.daemon and self.daemon.poll() is None)
        finally:
            self.result["duration_s"] = round(time.monotonic() - started, 3)
            self.stop()
        return self.result

    def stop(self) -> None:
        if self.daemon is not None and self.daemon.poll() is None:
            try:
                os.kill(self.daemon.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                self.daemon.wait(timeout=6)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(self.daemon.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    try:
                        os.kill(self.daemon.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                try:
                    self.daemon.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    pass
        if self._daemon_log is not None:
            try:
                self._daemon_log.close()
            except OSError:
                pass
        if self.app is not None:
            try:
                self.app.close()
            except Exception:  # noqa: BLE001
                pass
        if self.ssip is not None:
            try:
                self.ssip.close()
            except Exception:  # noqa: BLE001
                pass
        if self.session is not None:
            try:
                self.session.close()
            except Exception:  # noqa: BLE001
                pass


def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument(
        "--gorca",
        default=str(REPO_ROOT / "target" / "release" / "gorca"),
        help="release gorca daemon binary",
    )
    ap.add_argument("--rounds", type=int, default=4)
    ap.add_argument("--samples", type=int, default=200, help="samples per arm per round")
    ap.add_argument("--out", default=str(REPO_ROOT / "docs" / "reports"))
    ap.add_argument("--label", default="m19-10")
    return ap.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    gorca = str(Path(args.gorca).resolve())
    if not os.path.isfile(gorca) or not os.access(gorca, os.X_OK):
        print(f"m19_10_focus_ab: gorca binary not found/executable: {gorca}", file=sys.stderr)
        return 2
    env_meta = environment("release", gorca)
    runs: list[dict[str, Any]] = []
    arm_latencies: dict[str, list[float]] = {"disabled": [], "enabled": []}
    arm_missing = {"disabled": 0, "enabled": 0}
    arm_stray = {"disabled": 0, "enabled": 0}

    for rnd in range(args.rounds):
        order = ["disabled", "enabled"] if rnd % 2 == 0 else ["enabled", "disabled"]
        for arm in order:
            print(f"[round {rnd}] running {arm} ({args.samples} samples)...", flush=True)
            run = ArmRun(
                gorca_binary=gorca,
                arm=arm,
                accesskit=(arm == "enabled"),
                round_index=rnd,
                samples=args.samples,
            )
            res = run.run()
            runs.append(res)
            arm_latencies[arm].extend(res.get("latencies_ms", []))
            arm_missing[arm] += int(res.get("missing", 0))
            arm_stray[arm] += int(res.get("stray_speaks", 0))
            print(
                f"[round {rnd}] {arm}: {res.get('summary')} missing={res.get('missing')} "
                f"error={res.get('error')}",
                flush=True,
            )

    summaries = {arm: summarize(vals) for arm, vals in arm_latencies.items()}

    # Process checks: every disabled run must have no socket/fd/thread; every
    # enabled run must have the live listener socket.
    disabled_checks = [
        r.get("process_check", {})
        for r in runs
        if r.get("arm") == "disabled" and "process_check" in r
    ]
    enabled_checks = [
        r.get("process_check", {})
        for r in runs
        if r.get("arm") == "enabled" and "process_check" in r
    ]
    disabled_no_socket = bool(disabled_checks) and all(
        not c.get("configured_socket_exists")
        and not c.get("default_socket_exists")
        and not c.get("listener_inodes")
        and not c.get("fd_socket_refs")
        for c in disabled_checks
    )
    disabled_no_accesskit_thread = bool(disabled_checks) and all(
        not c.get("accesskit_thread_names") for c in disabled_checks
    )
    enabled_has_socket = bool(enabled_checks) and all(
        c.get("configured_socket_exists")
        and c.get("configured_socket_is_socket")
        and c.get("configured_socket_mode") == "0o600"
        and bool(c.get("listener_inodes"))
        and bool(c.get("fd_socket_refs"))
        for c in enabled_checks
    )
    thread_inventories = {
        arm: sorted(
            {
                tuple(sorted(c.get("thread_names", {}).items()))
                for c in checks
            }
        )
        for arm, checks in (("disabled", disabled_checks), ("enabled", enabled_checks))
    }
    same_thread_inventory = (
        bool(disabled_checks)
        and bool(enabled_checks)
        and len(thread_inventories["disabled"]) == 1
        and thread_inventories["disabled"] == thread_inventories["enabled"]
    )
    process_check_pass = (
        disabled_no_socket
        and disabled_no_accesskit_thread
        and enabled_has_socket
        and same_thread_inventory
    )

    disabled = summaries["disabled"]
    enabled = summaries["enabled"]
    delta = None
    abs_delta = None
    if disabled.get("p99") is not None and enabled.get("p99") is not None:
        delta = round(float(enabled["p99"]) - float(disabled["p99"]), 4)
        abs_delta = round(abs(delta), 4)
    errors = [r for r in runs if r.get("error")]
    missing_total = sum(arm_missing.values())
    gate_delta_pass = abs_delta is not None and abs_delta <= 0.1
    gate_pass = bool(
        not errors
        and missing_total == 0
        and process_check_pass
        and gate_delta_pass
        and len(runs) == 2 * args.rounds
    )
    status = "pass" if gate_pass else "fail"
    if gate_pass:
        reason = None
    elif errors:
        reason = f"{len(errors)} arm run(s) failed: {errors[0].get('error')}"
    elif missing_total:
        reason = f"{missing_total} focus SPEAK sample(s) missing"
    elif not process_check_pass:
        reason = "process check failed (socket/fd/thread/thread-inventory mismatch)"
    else:
        reason = f"absolute focus-latency delta p99 {abs_delta} ms > 0.1 ms"

    payload = {
        "kind": "gorca-block050-m19-10-focus-ab",
        "label": args.label,
        "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "environment": env_meta,
        "conditions": {
            "profile": "release",
            "gorca_binary": gorca,
            "gorca_sha256": subprocess.run(
                ["sha256sum", gorca],
                capture_output=True,
                text=True,
                check=False,
            ).stdout.split()[0],
            "rounds": args.rounds,
            "samples_per_arm_per_round": args.samples,
            "interleaving": "alternating arm order per round (disabled,enabled / enabled,disabled)",
            "pacing": f"{QUIET_AFTER_SPEAK_S * 1000:.0f} ms quiet after each SPEAK (> RAPID_FOCUS 20 ms)",
            "metric": "fakeapp focused=1 signal emit (CLOCK_MONOTONIC) -> SSIP SPEAK body receipt (CLOCK_MONOTONIC)",
            "quiet_host_note": env_meta.get("quiet_host_note"),
            "loadavg_before": _loadavg(),
            "loadavg_after": _loadavg(),
            "governor": _governor(),
        },
        "arms": {
            "disabled": {
                "summary": disabled,
                "missing": arm_missing["disabled"],
                "stray_speaks": arm_stray["disabled"],
            },
            "enabled": {
                "summary": enabled,
                "missing": arm_missing["enabled"],
                "stray_speaks": arm_stray["enabled"],
            },
        },
        "delta_p99": {
            "enabled_minus_disabled_ms": delta,
            "abs_delta_p99_ms": abs_delta,
            "adr_target_ms": 0.1,
            "adr_ceiling_ms": None,
            "note": "ADR-0014 M19-10 has no absolute latency ceiling; only Δp99 <= 0.1 ms",
            "gate_pass": gate_delta_pass,
        },
        "process_check": {
            "disabled_no_socket": disabled_no_socket,
            "disabled_no_accesskit_thread": disabled_no_accesskit_thread,
            "enabled_has_live_socket": enabled_has_socket,
            "same_thread_inventory_disabled_enabled": same_thread_inventory,
            "disabled_thread_inventory": [
                {k: v for k, v in inv} for inv in thread_inventories["disabled"]
            ],
            "enabled_thread_inventory": [
                {k: v for k, v in inv} for inv in thread_inventories["enabled"]
            ],
            "note": (
                "AccessKit connector is a supervised Tokio task on the existing runtime, not a "
                "dedicated OS thread; disabled adds no socket/Unix listener fd and no AccessKit "
                "thread, with an identical OS-thread inventory to the enabled arm"
            ),
            "gate_pass": process_check_pass,
        },
        "gate_m19_10": {
            "status": status,
            **({"reason": reason} if reason else {}),
            "target": "no socket, no AccessKit task/thread; focus-latency |Δp99| <= 0.1 ms vs baseline",
            "measurements": {
                "disabled_focus_dots_ms": disabled,
                "enabled_focus_dots_ms": enabled,
                "delta_p99_enabled_minus_disabled_ms": delta,
                "abs_delta_p99_ms": abs_delta,
                "process_check_pass": process_check_pass,
                "errors": len(errors),
                "missing": missing_total,
            },
        },
        "runs": runs,
    }
    report_path = write_report(args.out, "m19-10-focus-ab", payload)
    payload["report_path"] = report_path
    # Also print distinct summary lines for logs.
    print(f"REPORT {report_path}", flush=True)
    print(
        f"M19-10 disabled {summaries['disabled']} enabled {summaries['enabled']} "
        f"delta_p99(enabled-disabled)={delta} abs={abs_delta} process_pass={process_check_pass} "
        f"status={status}",
        flush=True,
    )
    return 0 if gate_pass else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
