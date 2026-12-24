#!/usr/bin/python3
"""Private-session takeover harness for ADR-0012 §2.7 (dispatcher + `gorca takeover`).

Covers the dispatcher state table, 20 switch-on/off cycles (no double start, no fallback
fight, no orphan process), crash-loop fallback and toggle-back, and the portable/system
takeover commands of the built `gorca` binary. Runs only inside tools/private-session.sh;
every path is under GORCA_HARNESS_DIR and only recorded PIDs / own process groups are signalled.
"""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import sys
import time

ROOT = os.environ.get("GORCA_HARNESS_DIR", "")
if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or not ROOT or "/gorca-h." not in ROOT:
    sys.exit("takeover_tests: refusing to run outside tools/private-session.sh")
if "/gorca-h." not in os.environ.get("DBUS_SESSION_BUS_ADDRESS", ""):
    sys.exit("takeover_tests: not the private session bus")

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
WORK = os.path.join(ROOT, "work", "takeover")
BIN = os.environ.get("GORCA_BIN") or os.path.join(REPO, "target/debug/gorca")
DISPATCHER = os.path.join(REPO, "tools/gorca-autostart")
FAKE_SYSTEMCTL = os.path.join(HERE, "fake_systemctl.py")
FAKE_ORCA = os.path.join(HERE, "fake_orca.py")
RECORDED_DISPATCHERS: list[int] = []
CHECKS: list[dict] = []


def check(name, ok, detail=None):
    CHECKS.append({"name": name, "ok": bool(ok), "detail": detail})
    if not ok:
        print("FAIL", name, json.dumps(detail, default=str) if detail is not None else "")
    return ok


def base_env(case: str, **extra):
    d = os.path.join(WORK, case)
    shutil.rmtree(d, ignore_errors=True)
    home = os.path.join(d, "home")
    cfg = os.path.join(d, "cfg")
    data = os.path.join(d, "data")
    state = os.path.join(d, "state")
    rt = os.path.join(d, "run")
    for p in (home, cfg, data, state, rt):
        os.makedirs(p, mode=0o700 if p == rt else 0o755, exist_ok=True)
    os.chmod(rt, 0o700)
    env = {
        "HOME": home,
        "XDG_CONFIG_HOME": cfg,
        "XDG_DATA_HOME": data,
        "XDG_CACHE_HOME": os.path.join(d, "cache"),
        "XDG_STATE_HOME": state,
        "XDG_RUNTIME_DIR": rt,
        "TMPDIR": os.path.join(ROOT, "tmp"),
        "GORCA_HARNESS_DIR": ROOT,
        "GORCA_PRIVATE_SESSION": "1",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/local/bin:/usr/bin:/bin",
    }
    env.update(extra)
    return env, d


def fake_env(case: str, **extra):
    env, d = base_env(case, **extra)
    bindir = os.path.join(d, "bin")
    no_orca = os.path.join(d, "bin-no-orca")
    os.makedirs(bindir)
    os.makedirs(no_orca)
    for name, target in (("systemctl", FAKE_SYSTEMCTL), ("orca", FAKE_ORCA)):
        os.symlink(target, os.path.join(bindir, name))
    os.symlink(FAKE_SYSTEMCTL, os.path.join(no_orca, "systemctl"))
    sd = os.path.join(d, "fake-systemd")
    orca_log = os.path.join(d, "orca.log")
    env["FAKE_SYSTEMD_DIR"] = sd
    env["FAKE_ORCA_LOG"] = orca_log
    env["PATH"] = bindir + ":/usr/bin:/bin"
    return env, d, bindir, no_orca, sd, orca_log


def fake_cmd(sd, *args, env=None):
    r = subprocess.run([FAKE_SYSTEMCTL, *args], env={**os.environ, "FAKE_SYSTEMD_DIR": sd,
                                                      **(env or {})},
                       capture_output=True, text=True, timeout=10)
    return r


def state_of(sd, unit=None):
    try:
        with open(os.path.join(sd, "state.json")) as f:
            st = json.load(f)
    except (OSError, ValueError):
        st = {}
    if unit is None:
        return st
    return st.get(unit, {}).get("state", "inactive")


def calls_of(sd):
    try:
        return [l.strip() for l in open(os.path.join(sd, "calls.log")) if l.strip()]
    except OSError:
        return []


def orca_lines(log):
    try:
        return [l for l in open(log) if l.strip()]
    except OSError:
        return []


def wait_until(fn, timeout=6.0, step=0.05):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if fn():
            return True
        time.sleep(step)
    return False


def pgid_alive(pgid):
    """Read-only /proc check: any non-zombie process still in the recorded process group?"""
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            stat = open(f"/proc/{name}/stat").read()
        except OSError:
            continue
        # fields after the comm in parentheses: state ppid pgrp ...
        rest = stat.rsplit(")", 1)[-1].split()
        if len(rest) >= 3 and rest[0] != "Z":
            try:
                if int(rest[2]) == pgid:
                    return int(name)
            except ValueError:
                pass
    return None


def start_dispatcher(env):
    p = subprocess.Popen([DISPATCHER], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         stdin=subprocess.DEVNULL, start_new_session=True)
    RECORDED_DISPATCHERS.append(p.pid)
    return p


def stop_dispatcher(p, sig=signal.SIGTERM, expect=143, wait_exit=True):
    try:
        os.kill(p.pid, sig)
    except ProcessLookupError:
        pass
    if not wait_exit:
        return None
    try:
        rc = p.wait(timeout=6)
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        rc = p.wait(timeout=3)
    return rc


def test_marker_absent():
    env, d, bindir, no_orca, sd, orca_log = fake_env("marker-off")
    r = subprocess.run([DISPATCHER], env=env, capture_output=True, text=True, timeout=10)
    lines = orca_lines(orca_log)
    check("marker absent: dispatcher execs Orca", r.returncode == 0 and len(lines) == 1
          and "argv=[]" in lines[0], {"rc": r.returncode, "orca": lines})
    check("marker absent: no systemctl calls", calls_of(sd) == [], calls_of(sd))
    # Missing Orca: exit 0, never start gorca.
    env2, d2, _, no_orca2, sd2, orca_log2 = fake_env("marker-off-no-orca")
    env2["PATH"] = no_orca2
    r2 = subprocess.run([DISPATCHER], env=env2, capture_output=True, text=True, timeout=10)
    check("marker absent, no Orca: exit 0 without gorca", r2.returncode == 0 and calls_of(sd2) == [],
          {"rc": r2.returncode, "calls": calls_of(sd2)})
    # Marker absent with fallback active: still execs Orca and never touches units.
    env3, d3, _, _, sd3, orca_log3 = fake_env("marker-off-fallback")
    fake_cmd(sd3, "--user", "_set", "gorca-fallback.service", "active")
    with open(os.path.join(sd3, "calls.log"), "w") as f:
        f.write("")
    r3 = subprocess.run([DISPATCHER], env=env3, capture_output=True, text=True, timeout=10)
    check("marker absent + fallback: exec Orca, units untouched",
          r3.returncode == 0 and len(orca_lines(orca_log3)) == 1 and calls_of(sd3) == [],
          {"rc": r3.returncode, "calls": calls_of(sd3)})


def test_20_cycles():
    env, d, bindir, no_orca, sd, orca_log = fake_env("cycles")
    marker = os.path.join(env["XDG_CONFIG_HOME"], "gorca", "takeover-enabled")
    os.makedirs(os.path.dirname(marker), exist_ok=True)
    with open(marker, "w") as f:
        f.write("# test marker\n")
    signal_expect = [(signal.SIGTERM, 143), (signal.SIGINT, 130), (signal.SIGHUP, 129)]
    bad = []
    double_starts = 0
    orphan_pids = []
    fallback_starts = 0
    for i in range(20):
        fake_cmd(sd, "--user", "_reset")
        with open(os.path.join(sd, "calls.log"), "w") as f:
            f.write("")
        fallback_active = i % 3 == 0
        if fallback_active:
            fake_cmd(sd, "--user", "_set", "gorca-fallback.service", "active")
        p = start_dispatcher(env)
        ok_active = wait_until(lambda: state_of(sd, "gorca.service") == "active", 5.0)
        time.sleep(0.15)
        if not ok_active or p.poll() is not None:
            bad.append({"cycle": i, "why": "did not stay active", "rc": p.poll(),
                        "state": state_of(sd), "calls": calls_of(sd)})
            stop_dispatcher(p)
            continue
        if state_of(sd, "gorca-fallback.service") != "inactive":
            bad.append({"cycle": i, "why": "fallback still active"})
        sig, expect = signal_expect[i % len(signal_expect)]
        # On one cycle model a fallback unit becoming active while gorca runs; the trap must
        # stop both of our units.
        if i == 5:
            fake_cmd(sd, "--user", "_set", "gorca-fallback.service", "active")
        rc = stop_dispatcher(p, sig, expect)
        if rc != expect:
            bad.append({"cycle": i, "why": "exit code", "got": rc, "expected": expect})
        calls = calls_of(sd)
        starts = sum(1 for c in calls if c == "--user start gorca.service")
        if starts != 1:
            bad.append({"cycle": i, "why": "gorca starts", "starts": starts})
            double_starts += max(0, starts - 1)
        fallback_starts += sum(1 for c in calls if c == "--user start gorca-fallback.service")
        if fallback_active:
            try:
                first_stop_fb = calls.index("--user stop gorca-fallback.service")
                first_reset = calls.index("--user reset-failed gorca.service")
                first_start = calls.index("--user start gorca.service")
                if not (first_stop_fb < first_reset < first_start):
                    bad.append({"cycle": i, "why": "fallback stop order", "calls": calls})
            except ValueError:
                bad.append({"cycle": i, "why": "missing fallback stop/reset/start", "calls": calls})
        if state_of(sd, "gorca.service") != "inactive":
            bad.append({"cycle": i, "why": "gorca active after stop", "state": state_of(sd)})
        if state_of(sd, "gorca-fallback.service") != "inactive":
            bad.append({"cycle": i, "why": "fallback active after stop", "state": state_of(sd)})
        if orca_lines(orca_log):
            bad.append({"cycle": i, "why": "Orca invoked under takeover"})
        if not wait_until(lambda: pgid_alive(p.pid) is None, 1.2):
            orphan_pids.append({"cycle": i, "pgid": p.pid, "pid": pgid_alive(p.pid)})
    check("20 switch cycles: clean state table", not bad, bad[:4])
    check("20 switch cycles: 0 double gorca starts", double_starts == 0, double_starts)
    check("20 switch cycles: 0 fallback starts / 0 Orca invocations",
          fallback_starts == 0 and not orca_lines(orca_log), {"fallback": fallback_starts,
                                                             "orca": orca_lines(orca_log)})
    check("20 switch cycles: 0 orphan processes", not orphan_pids, orphan_pids)


def test_crash_fallback():
    env, d, _, _, sd, orca_log = fake_env("crash-fallback")
    marker = os.path.join(env["XDG_CONFIG_HOME"], "gorca", "takeover-enabled")
    os.makedirs(os.path.dirname(marker), exist_ok=True)
    open(marker, "w").write("# marker\n")
    p = start_dispatcher(env)
    active = wait_until(lambda: state_of(sd, "gorca.service") == "active", 5.0)
    check("crash fallback: first start active", active and p.poll() is None, state_of(sd))
    # Model OnFailure after the third crash: gorca.service failed, fallback unit active/Orca.
    fake_cmd(sd, "--user", "_set", "gorca.service", "failed")
    fake_cmd(sd, "--user", "_set", "gorca-fallback.service", "active")
    try:
        rc = p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        stop_dispatcher(p)
        rc = "timeout"
    check("crash fallback: dispatcher exits when gorca fails",
          rc == 0 and state_of(sd, "gorca-fallback.service") == "active",
          {"rc": rc, "state": state_of(sd), "calls": calls_of(sd)})
    # Return via the switch (or Super+Alt+G): stop fallback first, reset, start gorca.
    with open(os.path.join(sd, "calls.log"), "w") as f:
        f.write("")
    p2 = start_dispatcher(env)
    active2 = wait_until(lambda: state_of(sd, "gorca.service") == "active", 5.0)
    calls = calls_of(sd)
    try:
        i_fb = calls.index("--user stop gorca-fallback.service")
        i_rs = calls.index("--user reset-failed gorca.service")
        i_st = calls.index("--user start gorca.service")
        ordered = i_fb < i_rs < i_st
    except ValueError:
        ordered = False
    check("crash fallback: return stops fallback before starting gorca",
          active2 and ordered and state_of(sd, "gorca-fallback.service") == "inactive",
          {"calls": calls})
    rc2 = stop_dispatcher(p2)
    check("crash fallback: final stop clean",
          rc2 == 143 and state_of(sd, "gorca.service") == "inactive"
          and state_of(sd, "gorca-fallback.service") == "inactive" and not orca_lines(orca_log),
          {"rc": rc2, "state": state_of(sd)})


def test_start_failure_modes():
    for case, mode, expect_rc, expect_fallback in (
        ("start-fail", "fail", 1, "inactive"),
        ("start-crash", "crash", 0, "active"),
    ):
        env, d, _, _, sd, orca_log = fake_env(case, FAKE_SYSTEMCTL_START=mode)
        marker = os.path.join(env["XDG_CONFIG_HOME"], "gorca", "takeover-enabled")
        os.makedirs(os.path.dirname(marker), exist_ok=True)
        open(marker, "w").write("# marker\n")
        p = start_dispatcher(env)
        try:
            rc = p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            rc = stop_dispatcher(p)
        st = state_of(sd)
        starts_fb = sum(1 for c in calls_of(sd) if c == "--user start gorca-fallback.service")
        fb_state = state_of(sd, "gorca-fallback.service")
        check(f"start mode {mode}: exit {expect_rc}, fallback {expect_fallback}, no direct fallback start",
              rc == expect_rc and fb_state == expect_fallback and starts_fb == 0
              and not orca_lines(orca_log),
              {"rc": rc, "state": st, "starts_fb": starts_fb, "orca": orca_lines(orca_log),
               "calls": calls_of(sd)})


def test_desktop_entry():
    ours = open(os.path.join(REPO, "contrib/autostart/orca-autostart.desktop")).read()
    required = [
        "Type=Application",
        "Exec=/usr/libexec/gorca/screen-reader-autostart",
        "NoDisplay=true",
        "AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled",
        "X-GNOME-AutoRestart=true",
        "OnlyShowIn=GNOME;MATE;Unity;Cinnamon;",
    ]
    missing = [k for k in required if k not in ours]
    check("replacement desktop entry mirrors Orca keys", not missing, missing)
    # The dispatcher is POSIX shell and passes sh -n / dash parse.
    r = subprocess.run(["/bin/sh", "-n", DISPATCHER], capture_output=True, text=True)
    check("dispatcher parses under /bin/sh", r.returncode == 0, r.stderr)


def run_gorca(args, env):
    return subprocess.run([BIN, *args], env=env, capture_output=True, text=True, timeout=20)


def test_takeover_cli():
    if not os.path.isfile(BIN):
        check("takeover CLI: gorca binary present", False, BIN)
        return
    env, d = base_env("takeover-cli")
    disp = os.path.join(d, "libexec/gorca/screen-reader-autostart")
    os.makedirs(os.path.dirname(disp))
    shutil.copy2(DISPATCHER, disp)
    os.chmod(disp, 0o755)
    divs = os.path.join(d, "var/lib/dpkg/diversions")
    os.makedirs(os.path.dirname(divs))
    open(divs, "w").write("")
    env.update({
        "GORCA_TAKEOVER_DISPATCHER": disp,
        "GORCA_TAKEOVER_SYSTEM_DISPATCHER": os.path.join(d, "no-system-dispatcher"),
        "GORCA_TAKEOVER_DIVERSIONS_FILE": divs,
    })
    cfg = env["XDG_CONFIG_HOME"]
    marker = os.path.join(cfg, "gorca/takeover-enabled")
    mask = os.path.join(cfg, "autostart/orca-autostart.desktop")
    entry = os.path.join(cfg, "autostart/gorca-autostart.desktop")

    r = run_gorca(["takeover", "status"], env)
    check("takeover status off/portable", r.returncode == 0 and "takeover = off" in r.stdout
          and "mode = portable" in r.stdout and "dispatcher_present = yes" in r.stdout, r.stdout + r.stderr)

    r = run_gorca(["takeover", "enable"], env)
    ok = (r.returncode == 0 and "takeover = enabled" in r.stdout and "mode = portable" in r.stdout
          and os.path.isfile(marker) and (os.stat(marker).st_mode & 0o777) == 0o644
          and os.path.isfile(mask) and os.path.isfile(entry))
    mask_text = open(mask).read() if os.path.exists(mask) else ""
    entry_text = open(entry).read() if os.path.exists(entry) else ""
    ok = ok and "Hidden=true" in mask_text and "X-GORCA-Takeover=true" in mask_text
    ok = ok and f"Exec={disp}" in entry_text and (
        "AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled" in entry_text)
    check("takeover enable portable writes marker/mask/entry (0644)", ok, r.stdout + r.stderr)

    r = run_gorca(["takeover", "status"], env)
    check("takeover status on/portable",
          r.returncode == 0 and "takeover = on" in r.stdout and "autostart_mask = ours" in r.stdout,
          r.stdout + r.stderr)

    # Foreign autostart files are never removed or overwritten.
    r = run_gorca(["takeover", "disable"], env)
    check("takeover disable portable removes our files",
          r.returncode == 0 and not os.path.exists(marker) and not os.path.exists(mask)
          and not os.path.exists(entry), r.stdout + r.stderr)
    os.makedirs(os.path.dirname(mask), exist_ok=True)
    open(mask, "w").write("# user file\n")
    r = run_gorca(["takeover", "disable"], env)
    check("takeover disable leaves foreign file with warning",
          r.returncode == 0 and os.path.exists(mask) and "left_unchanged" in r.stdout
          and "warning =" in r.stdout and open(mask).read() == "# user file\n",
          r.stdout + r.stderr)
    os.unlink(mask)
    open(mask, "w").write("# old own mask\nX-GORCA-Takeover=true\n")
    open(entry, "w").write("# old own entry\nX-GORCA-Takeover=true\n")
    open(marker, "w").write("# marker\n")

    # System package mode: diversion present, only marker + cleanup of our portable files.
    open(divs, "w").write(
        "/etc/xdg/autostart/orca-autostart.desktop\n"
        "/etc/xdg/autostart/orca-autostart.desktop.gorca-diverted\n"
        "gorca\n")
    env_sys = dict(env, GORCA_TAKEOVER_SYSTEM="1")
    r = run_gorca(["takeover", "enable"], env_sys)
    check("takeover enable system mode keeps marker, removes own portable files",
          r.returncode == 0 and "mode = system" in r.stdout and os.path.exists(marker)
          and not os.path.exists(mask) and not os.path.exists(entry), r.stdout + r.stderr)
    r = run_gorca(["takeover", "status"], env_sys)
    check("takeover status system/diversion",
          r.returncode == 0 and "mode = system" in r.stdout and "diversion = present" in r.stdout,
          r.stdout + r.stderr)

    # Missing dispatcher fails closed and writes nothing.
    if os.path.exists(marker):
        os.unlink(marker)
    env_missing = dict(env, GORCA_TAKEOVER_DISPATCHER=os.path.join(d, "missing-dispatcher"))
    r = run_gorca(["takeover", "enable"], env_missing)
    check("takeover enable missing dispatcher fails closed",
          r.returncode != 0 and r.stderr.strip() != "" and not os.path.exists(marker),
          r.stdout + r.stderr)

    # Russian summary from LANG.
    env_ru = dict(env, LANG="ru_RU.UTF-8", LC_ALL="ru_RU.UTF-8")
    r = run_gorca(["takeover", "status"], env_ru)
    check("takeover status localized ru", r.returncode == 0 and "Перехват" in r.stdout,
          r.stdout + r.stderr)


def main():
    # tools/private-session.sh runs its command as a background job of a non-interactive shell,
    # which leaves SIGINT ignored in this process and would be inherited by the dispatcher.
    # Restore the default disposition so the dispatcher's INT trap can be exercised.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    os.makedirs(WORK, exist_ok=True)
    tests = [test_marker_absent, test_20_cycles, test_crash_fallback,
             test_start_failure_modes, test_desktop_entry, test_takeover_cli]
    try:
        for t in tests:
            t()
    finally:
        for pid in RECORDED_DISPATCHERS:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
    passed = sum(1 for c in CHECKS if c["ok"])
    out = os.environ.get("GORCA_TAKEOVER_OUT")
    report = {"checks": CHECKS, "passed": passed, "failed": len(CHECKS) - passed,
              "all_pass": passed == len(CHECKS)}
    if out:
        os.makedirs(os.path.dirname(out), exist_ok=True)
        json.dump(report, open(out, "w"), indent=2)
    print(json.dumps(report, indent=2))
    return 0 if report["all_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
