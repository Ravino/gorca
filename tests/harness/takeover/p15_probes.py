#!/usr/bin/python3
"""P-15 verification probes for ADR-0012 §2.7 (private session only).

Run only inside tools/private-session.sh. Every mutation is inside the private session's
HOME/XDG dirs or a fresh directory under GORCA_HARNESS_DIR; host systemd user manager, host
GSettings/dconf, host automounts and the live autostart directory are never touched. Signals go
only to recorded PIDs started here.

Probes:
  * Orca 48.1 installed autostart desktop entry facts;
  * gnome-session dummy session autostart lifecycle under the GSettings screen-reader key,
    toggled through a private dconf-service;
  * nested private `systemd --user` on systemd 257: `systemctl --user start --wait` semantics;
  * private-root `dpkg-divert` install/remove restore with the real preinst/postrm content;
  * extension metadata shell-version and installed gnome-shell version.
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
SESSION = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
A11Y = os.environ.get("AT_SPI_BUS_ADDRESS", "")
if os.environ.get("GORCA_PRIVATE_SESSION") != "1" or not ROOT or "/gorca-h." not in ROOT:
    sys.exit("p15_probes: refusing to run outside tools/private-session.sh")
if "/gorca-h." not in SESSION or "/gorca-h." not in A11Y:
    sys.exit("p15_probes: session/a11y bus is not the private harness bus")

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
WORK = os.path.join(ROOT, "work", "p15")
ORCA_DESKTOP = "/etc/xdg/autostart/orca-autostart.desktop"


def clean_env(**extra):
    env = {k: v for k, v in os.environ.items() if k.startswith(("XDG_", "DBUS_", "AT_SPI_", "GORCA_"))}
    env.update({"HOME": os.environ["HOME"], "LANG": "C.UTF-8", "PATH": "/usr/local/bin:/usr/bin:/bin"})
    env.update(extra)
    return env


def run(cmd, env=None, timeout=20):
    t0 = time.monotonic()
    r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=timeout)
    return {"cmd": cmd, "rc": r.returncode, "stdout": r.stdout.strip()[:800],
            "stderr": r.stderr.strip()[:800], "elapsed_s": round(time.monotonic() - t0, 3)}


def write(path, text, mode=0o644):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)
    os.chmod(path, mode)


def parse_desktop(path):
    out = {}
    with open(path) as f:
        for raw in f:
            line = raw.strip()
            if not line or line.startswith("#") or line.startswith("["):
                continue
            if "=" in line:
                k, v = line.split("=", 1)
                out[k] = v
    return out


def stop_pgid(pid, grace=2.0):
    if pid is None:
        return
    try:
        os.killpg(pid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        return
    end = time.monotonic() + grace
    while time.monotonic() < end:
        try:
            os.killpg(pid, 0)
        except ProcessLookupError:
            return
        except PermissionError:
            return
        time.sleep(0.05)
    try:
        os.killpg(pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def probe_orca_desktop():
    res = {"path": ORCA_DESKTOP, "exists": os.path.isfile(ORCA_DESKTOP)}
    if res["exists"]:
        res["mode"] = oct(os.stat(ORCA_DESKTOP).st_mode & 0o777)
        res["keys"] = parse_desktop(ORCA_DESKTOP)
        res["exec"] = res["keys"].get("Exec")
        res["autostart_condition"] = res["keys"].get("AutostartCondition")
        res["try_exec"] = res["keys"].get("TryExec")
    ver = subprocess.run(["dpkg-query", "-W", "-f=${Version}", "orca"], capture_output=True, text=True)
    res["orca_version"] = ver.stdout.strip() if ver.returncode == 0 else None
    ours = parse_desktop(os.path.join(REPO, "contrib/autostart/orca-autostart.desktop"))
    compare = ["Type", "NoDisplay", "AutostartCondition", "X-GNOME-AutoRestart", "OnlyShowIn"]
    res["mirrors_common_keys"] = {
        k: (ours.get(k) == res.get("keys", {}).get(k)) for k in compare
    }
    res["ours_exec"] = ours.get("Exec")
    res["ours_extra_marker"] = ours.get("X-GORCA-Takeover")
    res["pass"] = (
        res["exists"]
        and res["exec"] == "orca"
        and res["autostart_condition"]
        == "GSettings org.gnome.desktop.a11y.applications screen-reader-enabled"
        and res["ours_exec"] == "/usr/libexec/gorca/screen-reader-autostart"
        and all(res["mirrors_common_keys"].values())
    )
    return res


def probe_gnome_session_toggle():
    """Private gnome-session dummy session + private dconf-service, coupled to GSettings."""
    d = os.path.join(WORK, "gnome-session")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    conf = os.path.join(d, "xdg-config")
    os.makedirs(conf)
    empty_xdg = os.path.join(d, "empty-xdg")
    os.makedirs(empty_xdg)
    app_log = os.path.join(d, "app.log")
    app = os.path.join(d, "p15_app.py")
    write(app, """#!/usr/bin/python3
import os, signal, sys, time
log = os.environ["P15_APP_LOG"]
def w(kind):
    with open(log, "a") as f:
        f.write("%s %d %.3f\\n" % (kind, os.getpid(), time.time()))
w("START")
def stop(*_):
    w("STOP")
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)
signal.signal(signal.SIGHUP, stop)
while True:
    time.sleep(0.1)
""", 0o755)
    autostart = os.path.join(d, "autostart")
    os.makedirs(autostart)
    write(os.path.join(autostart, "p15-probe.desktop"), f"""[Desktop Entry]
Type=Application
Name=P15 Probe
Exec={app}
NoDisplay=true
AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled
OnlyShowIn=GNOME;
""")
    env = clean_env(
        GSETTINGS_BACKEND="dconf",
        XDG_CONFIG_HOME=conf,
        XDG_CONFIG_DIRS=empty_xdg,
        XDG_CURRENT_DESKTOP="GNOME",
        DESKTOP_SESSION="gnome",
        P15_APP_LOG=app_log,
    )
    log_path = os.path.join(d, "gnome-session.log")
    dconf_pid = None
    session_pid = None
    app_pids: list[int] = []
    res = {"pass": False}

    def events():
        if not os.path.exists(app_log):
            return []
        return [line.split()[0] for line in open(app_log) if line.strip()]

    def wait_for(fn, timeout=8.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if fn():
                return True
            time.sleep(0.1)
        return False

    try:
        # Private dconf service on the private session bus; never the host dconf/gsettings.
        dconf = subprocess.Popen(["/usr/libexec/dconf-service"], env=env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 stdin=subprocess.DEVNULL, start_new_session=True)
        dconf_pid = dconf.pid
        time.sleep(0.4)
        r = run(["/usr/bin/gsettings", "set",
                 "org.gnome.desktop.a11y.applications", "screen-reader-enabled", "false"], env=env)
        res["dconf_set_false"] = r
        if r["rc"] != 0:
            raise RuntimeError("private dconf gsettings set failed")
        sl = open(log_path, "wb")
        sess = subprocess.Popen(
            ["/usr/libexec/gnome-session-binary", "--session=gnome-dummy",
             "--autostart=" + autostart, "--debug"],
            env=env, stdout=sl, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
            start_new_session=True)
        sl.close()
        session_pid = sess.pid
        # Wait for org.gnome.SessionManager on the private session bus.
        owned = False
        end = time.monotonic() + 10
        while time.monotonic() < end:
            g = run(["/usr/bin/gdbus", "call", "--session", "--dest", "org.freedesktop.DBus",
                     "--object-path", "/org/freedesktop/DBus", "--method",
                     "org.freedesktop.DBus.GetNameOwner", "org.gnome.SessionManager"], env=env)
            if g["rc"] == 0:
                owned = True
                break
            if sess.poll() is not None:
                break
            time.sleep(0.1)
        res["session_owner"] = owned
        res["session_alive"] = sess.poll() is None
        if not owned or sess.poll() is not None:
            raise RuntimeError("gnome-session did not start in the private session")
        time.sleep(1.5)
        res["events_initial_false"] = events()
        # Toggle the GSettings key through the private dconf service.
        r = run(["/usr/bin/gsettings", "set",
                 "org.gnome.desktop.a11y.applications", "screen-reader-enabled", "true"], env=env)
        res["dconf_set_true"] = r
        started = wait_for(lambda: "START" in events(), 8.0)
        res["started_on_true"] = started
        time.sleep(0.5)
        res["events_after_true"] = events()
        for line in (open(app_log) if os.path.exists(app_log) else []):
            parts = line.split()
            if parts and parts[0] == "START":
                app_pids.append(int(parts[1]))
        alive_after_start = [p for p in app_pids if os.path.exists(f"/proc/{p}")]
        res["app_pid_alive_after_start"] = alive_after_start
        r = run(["/usr/bin/gsettings", "set",
                 "org.gnome.desktop.a11y.applications", "screen-reader-enabled", "false"], env=env)
        res["dconf_set_false_again"] = r
        stopped = wait_for(lambda: "STOP" in events(), 8.0)
        res["stopped_on_false"] = stopped
        res["events_after_false"] = events()
        # Clean session termination (logout path): gnome-session stops its autostart apps.
        os.killpg(session_pid, signal.SIGTERM)
        try:
            sess.wait(timeout=8)
        except subprocess.TimeoutExpired:
            stop_pgid(session_pid)
        session_pid = None
        wait_for(lambda: "STOP" in events(), 5.0)
        res["events_after_exit"] = events()
        res["pass"] = (
            res.get("session_owner", False)
            and res.get("session_alive", False)
            and res.get("started_on_true", False)
            and res.get("stopped_on_false", False)
            and bool(alive_after_start)
            and events().count("START") == 1
            and events().count("STOP") >= 1
        )
    except Exception as e:  # noqa: BLE001
        res["error"] = repr(e)
        try:
            res["session_log_tail"] = open(log_path, errors="replace").read()[-1500:]
        except OSError:
            pass
    finally:
        for p in app_pids:
            try:
                alive = os.path.exists(f"/proc/{p}")
            except OSError:
                alive = False
            if alive:
                try:
                    os.kill(p, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        if session_pid is not None:
            stop_pgid(session_pid)
        if dconf_pid is not None:
            stop_pgid(dconf_pid)
    return res


def probe_xdg_mask_precedence():
    """gnome-session: ~/.config/autostart/orca-autostart.desktop Hidden=true masks the
    system XDG_CONFIG_DIRS entry of the same name (portable takeover mask)."""
    d = os.path.join(WORK, "xdg-mask")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    conf = os.path.join(d, "xdg-config")
    sys_cfg = os.path.join(d, "xdg-system")
    os.makedirs(os.path.join(conf, "autostart"))
    os.makedirs(os.path.join(sys_cfg, "autostart"))
    sys_log = os.path.join(d, "system-app.log")
    app = os.path.join(d, "p15_sys_app.py")
    write(app, """#!/usr/bin/python3
import os, signal, sys, time
log = os.environ["P15_SYS_LOG"]
def w(kind):
    with open(log, "a") as f:
        f.write("%s %d %.3f\\n" % (kind, os.getpid(), time.time()))
w("START")
def stop(*_):
    w("STOP")
    sys.exit(0)
for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
    signal.signal(s, stop)
while True:
    time.sleep(0.1)
""", 0o755)
    write(os.path.join(sys_cfg, "autostart", "orca-autostart.desktop"), f"""[Desktop Entry]
Type=Application
Name=System Orca
Exec={app}
NoDisplay=true
AutostartCondition=GSettings org.gnome.desktop.a11y.applications screen-reader-enabled
OnlyShowIn=GNOME;
""")
    mask = os.path.join(conf, "autostart", "orca-autostart.desktop")
    write(mask, """[Desktop Entry]
Type=Application
Name=Orca Screen Reader
Hidden=true
X-GORCA-Takeover=true
""")
    env = clean_env(
        GSETTINGS_BACKEND="dconf",
        XDG_CONFIG_HOME=conf,
        XDG_CONFIG_DIRS=sys_cfg,
        XDG_CURRENT_DESKTOP="GNOME",
        DESKTOP_SESSION="gnome",
        P15_SYS_LOG=sys_log,
    )
    dconf_pid = None
    session_pid = None
    app_pids: list[int] = []
    res = {"pass": False, "mask_path": mask}

    def events():
        if not os.path.exists(sys_log):
            return []
        return [line.split()[0] for line in open(sys_log) if line.strip()]

    def wait_for(fn, timeout=8.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if fn():
                return True
            time.sleep(0.1)
        return False

    def start_session(tag):
        log_path = os.path.join(d, f"gnome-session-{tag}.log")
        f = open(log_path, "wb")
        p = subprocess.Popen(
            ["/usr/libexec/gnome-session-binary", "--session=gnome-dummy", "--debug"],
            env=env, stdout=f, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
            start_new_session=True)
        f.close()
        end = time.monotonic() + 10
        while time.monotonic() < end:
            g = run(["/usr/bin/gdbus", "call", "--session", "--dest", "org.freedesktop.DBus",
                     "--object-path", "/org/freedesktop/DBus", "--method",
                     "org.freedesktop.DBus.GetNameOwner", "org.gnome.SessionManager"], env=env)
            if g["rc"] == 0:
                return p
            if p.poll() is not None:
                break
            time.sleep(0.1)
        stop_pgid(p.pid)
        raise RuntimeError("gnome-session did not start for " + tag)

    def stop_session(p):
        try:
            os.killpg(p.pid, signal.SIGTERM)
            p.wait(timeout=8)
        except (ProcessLookupError, subprocess.TimeoutExpired):
            stop_pgid(p.pid)

    try:
        dconf = subprocess.Popen(["/usr/libexec/dconf-service"], env=env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 stdin=subprocess.DEVNULL, start_new_session=True)
        dconf_pid = dconf.pid
        time.sleep(0.4)
        r = run(["/usr/bin/gsettings", "set",
                 "org.gnome.desktop.a11y.applications", "screen-reader-enabled", "true"], env=env)
        if r["rc"] != 0:
            raise RuntimeError("private dconf set true failed")
        # 1) Mask present: the system autostart entry must not run.
        session_pid = start_session("masked")
        time.sleep(2.0)
        res["masked_events"] = events()
        res["masked_no_start"] = "START" not in events()
        stop_session(session_pid)
        session_pid = None
        # 2) Mask removed: the same system entry starts.
        os.unlink(mask)
        session_pid = start_session("unmasked")
        started = wait_for(lambda: "START" in events(), 8.0)
        res["unmasked_started"] = started
        res["unmasked_events"] = events()
        for line in (open(sys_log) if os.path.exists(sys_log) else []):
            parts = line.split()
            if parts and parts[0] == "START":
                app_pids.append(int(parts[1]))
        time.sleep(0.3)
        res["app_alive_after_start"] = [p for p in app_pids if os.path.exists(f"/proc/{p}")]
        stop_session(session_pid)
        session_pid = None
        wait_for(lambda: "STOP" in events(), 5.0)
        res["events_after_cleanup"] = events()
        res["pass"] = (res.get("masked_no_start", False)
                       and res.get("unmasked_started", False)
                       and bool(res.get("app_alive_after_start"))
                       and events().count("START") == 1)
    except Exception as e:  # noqa: BLE001
        res["error"] = repr(e)
    finally:
        for p in app_pids:
            if os.path.exists(f"/proc/{p}"):
                try:
                    os.kill(p, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        if session_pid is not None:
            stop_pgid(session_pid)
        if dconf_pid is not None:
            stop_pgid(dconf_pid)
    return res


def probe_systemd_wait():
    """Nested private `systemd --user`: does `systemctl --user start --wait` wait for stop?"""
    d = os.path.join(WORK, "systemd")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    rt = os.environ["XDG_RUNTIME_DIR"]
    env = clean_env(XDG_RUNTIME_DIR=rt, DBUS_SESSION_BUS_ADDRESS=SESSION)
    log_path = os.path.join(d, "systemd.log")
    res = {"pass": False, "runtime_dir": rt}
    sdp = None
    main_pid = None
    try:
        f = open(log_path, "wb")
        sdp = subprocess.Popen(["/usr/lib/systemd/systemd", "--user"], env=env,
                               stdout=f, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                               start_new_session=True)
        f.close()
        ready = False
        end = time.monotonic() + 12
        while time.monotonic() < end:
            r = run(["/usr/bin/systemctl", "--user", "show-environment"], env=env, timeout=10)
            if r["rc"] == 0:
                ready = True
                break
            if sdp.poll() is not None:
                break
            time.sleep(0.1)
        res["manager_ready"] = ready
        if not ready:
            raise RuntimeError("nested systemd --user did not become ready")
        unit_dir = os.path.join(env["XDG_CONFIG_HOME"], "systemd", "user")
        write(os.path.join(unit_dir, "p15-wait.service"), """[Service]
Type=simple
ExecStart=/bin/sh -c 'sleep 2'
""")
        write(os.path.join(unit_dir, "p15-hold.service"), """[Service]
Type=simple
ExecStart=/bin/sleep 30
""")
        res["daemon_reload"] = run(["/usr/bin/systemctl", "--user", "daemon-reload"], env=env)
        res["start_wait"] = run(
            ["/usr/bin/systemctl", "--user", "start", "--wait", "p15-wait.service"], env=env, timeout=15)
        res["start_wait_is_active"] = run(
            ["/usr/bin/systemctl", "--user", "is-active", "p15-wait.service"], env=env)
        res["start_nowait"] = run(
            ["/usr/bin/systemctl", "--user", "start", "p15-hold.service"], env=env, timeout=10)
        res["hold_is_active"] = run(
            ["/usr/bin/systemctl", "--user", "is-active", "p15-hold.service"], env=env)
        mp = run(["/usr/bin/systemctl", "--user", "show", "-p", "MainPID", "--value",
                  "p15-hold.service"], env=env)
        res["hold_mainpid"] = mp["stdout"]
        if mp["stdout"].isdigit() and int(mp["stdout"]) > 0:
            main_pid = int(mp["stdout"])
        res["stop_hold"] = run(["/usr/bin/systemctl", "--user", "stop", "p15-hold.service"], env=env)
        res["hold_is_active_after_stop"] = run(
            ["/usr/bin/systemctl", "--user", "is-active", "p15-hold.service"], env=env)
        res["pass"] = (
            res["manager_ready"]
            and res["start_wait"]["rc"] == 0
            and res["start_wait"]["elapsed_s"] >= 1.7
            and res["start_wait_is_active"]["rc"] != 0
            and res["start_nowait"]["rc"] == 0
            and res["start_nowait"]["elapsed_s"] < 2.5
            and res["hold_is_active"]["stdout"] == "active"
            and res["stop_hold"]["rc"] == 0
        )
    except Exception as e:  # noqa: BLE001
        res["error"] = repr(e)
        try:
            res["systemd_log_tail"] = open(log_path, errors="replace").read()[-1200:]
        except OSError:
            pass
    finally:
        if main_pid and os.path.exists(f"/proc/{main_pid}"):
            try:
                os.kill(main_pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        if sdp is not None:
            stop_pgid(sdp.pid)
        # systemd --user creates mode-000 run/systemd/inaccessible/* entries; make the private
        # session's temp root removable by tools/private-session.sh.
        sub = os.path.join(rt, "systemd", "inaccessible")
        if os.path.isdir(sub):
            subprocess.run(["chmod", "-R", "u+rwX", sub], capture_output=True)
            try:
                os.chmod(sub, 0o700)
            except OSError:
                pass
    return res


def probe_dpkg_divert_restore():
    """Real dpkg-divert under a private --root, driven by the real preinst/postrm content."""
    d = os.path.join(WORK, "dpkg-divert")
    shutil.rmtree(d, ignore_errors=True)
    root = os.path.join(d, "root")
    bindir = os.path.join(d, "bin")
    home = os.path.join(d, "home")
    os.makedirs(bindir)
    os.makedirs(home)
    os.makedirs(os.path.join(root, "etc/xdg/autostart"))
    os.makedirs(os.path.join(root, "var/lib/dpkg"))
    real = os.path.join(root, "etc/xdg/autostart/orca-autostart.desktop")
    original = b"[Desktop Entry]\nType=Application\nName=Orca Screen Reader\nExec=orca\n"
    with open(real, "wb") as f:
        f.write(original)
    wrapper = os.path.join(bindir, "dpkg-divert")
    write(wrapper, """#!/bin/sh
exec /usr/bin/dpkg-divert --root "$P15_FAKE_ROOT" "$@"
""", 0o755)
    env = clean_env(PATH=bindir + ":/usr/bin:/bin", P15_FAKE_ROOT=root, HOME=home)
    preinst = os.path.join(REPO, "contrib/autostart/preinst")
    postrm = os.path.join(REPO, "contrib/autostart/postrm")
    res = {"pass": False, "root": root}
    try:
        res["preinst"] = run(["/bin/sh", preinst, "install"], env=env)
        diverted = real + ".gorca-diverted"
        res["after_preinst"] = {
            "real_exists": os.path.exists(real),
            "diverted_exists": os.path.exists(diverted),
            "diverted_bytes_match": os.path.exists(diverted) and open(diverted, "rb").read() == original,
        }
        # Simulate dpkg unpacking our replacement, then removing it before postrm runs.
        with open(real, "wb") as f:
            f.write(open(os.path.join(REPO, "contrib/autostart/orca-autostart.desktop"), "rb").read())
        os.unlink(real)
        res["postrm_remove"] = run(["/bin/sh", postrm, "remove"], env=env)
        res["after_postrm"] = {
            "real_exists": os.path.exists(real),
            "bytes_match": os.path.exists(real) and open(real, "rb").read() == original,
            "diverted_exists": os.path.exists(diverted),
            "diversions_empty": open(os.path.join(root, "var/lib/dpkg/diversions")).read().strip() == ""
            if os.path.exists(os.path.join(root, "var/lib/dpkg/diversions")) else True,
            "home_untouched": os.listdir(home) == [],
        }
        # Idempotent postrm (no diversion present) and repeated preinst.
        res["postrm_again"] = run(["/bin/sh", postrm, "purge"], env=env)
        res["preinst_again"] = run(["/bin/sh", preinst, "install"], env=env)
        res["pass"] = (
            res["preinst"]["rc"] == 0
            and res["after_preinst"]["real_exists"] is False
            and res["after_preinst"]["diverted_exists"] is True
            and res["after_preinst"]["diverted_bytes_match"] is True
            and res["postrm_remove"]["rc"] == 0
            and res["after_postrm"]["real_exists"] is True
            and res["after_postrm"]["bytes_match"] is True
            and res["after_postrm"]["diverted_exists"] is False
            and res["after_postrm"]["diversions_empty"] is True
            and res["after_postrm"]["home_untouched"] is True
        )
    except Exception as e:  # noqa: BLE001
        res["error"] = repr(e)
    return res


def probe_metadata():
    meta_path = os.path.join(REPO, "contrib/gnome-shell-extension/gorca-helper@gorca/metadata.json")
    meta = json.load(open(meta_path))
    shell = subprocess.run(["gnome-shell", "--version"], capture_output=True, text=True)
    shell_version = shell.stdout.strip() if shell.returncode == 0 else None
    return {
        "path": meta_path,
        "shell_version": meta.get("shell-version"),
        "installed_shell": shell_version,
        "note": "49/current cannot be verified on this Debian 13 host (GNOME Shell 48 only)",
        "pass": bool(meta.get("shell-version")),
    }


def main():
    os.makedirs(WORK, exist_ok=True)
    sections = {
        "orca_autostart": probe_orca_desktop(),
        "gnome_session_toggle": probe_gnome_session_toggle(),
        "xdg_mask_precedence": probe_xdg_mask_precedence(),
        "systemd_start_wait": probe_systemd_wait(),
        "dpkg_divert_restore": probe_dpkg_divert_restore(),
        "extension_metadata": probe_metadata(),
    }
    report = dict(sections)
    report["passed"] = sum(1 for v in sections.values() if v.get("pass"))
    report["failed"] = len(sections) - report["passed"]
    report["all_pass"] = report["failed"] == 0
    out = os.environ.get("GORCA_P15_OUT")
    if out:
        os.makedirs(os.path.dirname(out), exist_ok=True)
        with open(out, "w") as f:
            json.dump(report, f, indent=2)
    print(json.dumps(report, indent=2))
    return 0 if report["all_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
