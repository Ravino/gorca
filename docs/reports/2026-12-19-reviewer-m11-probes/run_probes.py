#!/usr/bin/python3
"""Reviewer probes for M11: bundle perms/redaction, sd_notify cadence, in-daemon chord + bundle.
Runs inside tools/private-session.sh; writes small artifacts to $PROBE_DIR."""
import io
import json
import os
import signal
import socket
import stat
import subprocess
import sys
import tarfile
import time
from pathlib import Path

sys.path.insert(0, "<repo>/tests/harness")
import m11_gates as G  # noqa: E402

BIN = Path("/dev/shm/gorca-m11-review-target/debug/gorca")
PROBE = Path(os.environ["PROBE_DIR"])
PROBE.mkdir(parents=True, exist_ok=True)
OUT = {}


def log(*a):
    print(*a, flush=True)


def mode(p: Path) -> str:
    return oct(stat.S_IMODE(p.stat().st_mode))


def extract(bundle: Path):
    raw = subprocess.run(["zstd", "-dc", str(bundle)], capture_output=True, timeout=20)
    if raw.returncode != 0:
        return None, {}
    entries = {}
    with tarfile.open(fileobj=io.BytesIO(raw.stdout), mode="r:") as tf:
        for m in tf.getmembers():
            if m.isfile():
                f = tf.extractfile(m)
                entries[m.name] = f.read() if f else b""
    return b"\n".join(entries.values()), entries


# ---------------------------------------------------------------------------
# A: gorca diag CLI bundle permissions and redaction
log("=== A: diag CLI permissions + redaction ===")
wd = G.new_workdir("revprobeA")
env = G.private_env(wd)
cfg, st = G.config_dir(wd), G.state_dir(wd)
G._mkdir(cfg); G._mkdir(st / "crash")
home = Path(env["HOME"])
(cfg / "gorca.toml").write_text(f"# saved near {home}/notes\nschema = 2\n[speech]\nrate = 50\n")
(st / "session.toml").write_text(f'schema = 1\nphase = "running"\nnote = "{home}/state"\n')
crash = st / "crash" / "report-20261219T101010Z-4242.toml"
crash.write_text(
    'schema = 1\nkind = "panic"\n'
    f'message = "panic at {home}/work password=abc/def token=tok_plain Authorization: Bearer eyJ/PAYLOAD"\n'
    'json_note = \'{"password": "JSONPASS-7", "token": "JSONTOKEN-8"}\'\n'
    'slash_line = "password=one/two?three four=5"\n'
    'quoted = "password = QUOTED-PASS-9"\n'
)
bundle = PROBE / "diag-newdir" / "bundle.tar.zst"
if bundle.parent.exists():
    import shutil
    shutil.rmtree(bundle.parent)
r = subprocess.run(["bash", "-c", f"umask 022; exec {BIN} diag --out {bundle} --no-journal"],
                   env=env, capture_output=True, text=True, timeout=25)
blob, entries = extract(bundle) if bundle.is_file() else (None, {})
crash_txt = entries.get("crash/report-20261219T101010Z-4242.toml", b"").decode("utf-8", "replace")
leaks = {n: (n in crash_txt) for n in (
    "abc/def", "/def", "eyJ/PAYLOAD", "/PAYLOAD", "JSONPASS-7", "JSONTOKEN-8",
    "tok_plain", "QUOTED-PASS-9", "one/two", "/two", str(home))}
control = {"has_secret_marker": "<secret>" in crash_txt, "graph_or": "~" in crash_txt}
OUT["A"] = {
    "rc": r.returncode, "stdout": r.stdout.strip(), "stderr": r.stderr.strip()[:300],
    "dir_mode": mode(bundle.parent) if bundle.parent.exists() else None,
    "bundle_mode": mode(bundle) if bundle.is_file() else None,
    "entries": sorted(entries), "leaks": leaks, "control": control,
}
(PROBE / "crash-redacted.toml").write_text(crash_txt)
log(json.dumps(OUT["A"], indent=2))

# CLI --with-presentation-log: what does it actually contain?
bundle2 = PROBE / "diag-pres" / "bundle.tar.zst"
r2 = subprocess.run([str(BIN), "diag", "--out", str(bundle2), "--with-presentation-log", "--no-journal"],
                    env=env, capture_output=True, text=True, timeout=25)
_, entries2 = extract(bundle2) if bundle2.is_file() else (None, {})
OUT["A2"] = {
    "rc": r2.returncode,
    "entries": sorted(entries2),
    "presentation_log": entries2.get("presentation.log", b"").decode("utf-8", "replace")[:400],
    "manifest": entries2.get("manifest.toml", b"").decode("utf-8", "replace")[:600],
}
log(json.dumps(OUT["A2"], indent=2))

# ---------------------------------------------------------------------------
# B: sd_notify READY / WATCHDOG cadence / STOPPING
log("=== B: sd_notify ===")
wd = G.new_workdir("revprobeB")
env = G.private_env(wd)
ssip = G.SsipMock(wd / "speechd.sock")
empty = G._mkdir(wd / "empty_ext")
cmd = G.gorca_cmd(BIN, ssip.path, empty, ["--impersonate-orca"])
sock_path = wd / "notify.sock"
lsn = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
lsn.bind(str(sock_path))
lsn.settimeout(0.02)
run_env = dict(env)
run_env["NOTIFY_SOCKET"] = str(sock_path)
run_env["WATCHDOG_USEC"] = "2000000"
dlog = open(wd / "daemon.log", "wb")
p = subprocess.Popen(cmd, env=run_env, stdout=dlog, stderr=subprocess.STDOUT, start_new_session=True)
t0 = time.monotonic()
msgs = []
while time.monotonic() - t0 < 1.6:
    try:
        d = lsn.recv(4096)
        msgs.append((round((time.monotonic() - t0) * 1000.0, 1), d.decode("utf-8", "replace").strip()))
    except socket.timeout:
        continue
p.send_signal(signal.SIGTERM)
stop_deadline = time.monotonic() + 5.0
while time.monotonic() < stop_deadline:
    try:
        d = lsn.recv(4096)
        msgs.append((round((time.monotonic() - t0) * 1000.0, 1), d.decode("utf-8", "replace").strip()))
    except socket.timeout:
        if p.poll() is not None:
            break
        continue
try:
    rc = p.wait(timeout=5.0)
except subprocess.TimeoutExpired:
    p.kill(); rc = p.wait(timeout=3.0)
dlog.close()
wdogs = [t for t, m in msgs if m == "WATCHDOG=1"]
intervals = [round(b - a, 1) for a, b in zip(wdogs, wdogs[1:])]
OUT["B"] = {
    "rc": rc,
    "msgs": msgs,
    "ready_present": any(m == "READY=1" for _, m in msgs),
    "watchdog_count": len(wdogs),
    "watchdog_intervals_ms": intervals,
    "stopping_present": any(m == "STOPPING=1" for _, m in msgs),
}
log(json.dumps(OUT["B"], indent=2))
lsn.close()

# Control: no WATCHDOG_USEC -> no WATCHDOG=1
wd = G.new_workdir("revprobeB2")
env = G.private_env(wd)
ssip2 = G.SsipMock(wd / "speechd.sock")
empty2 = G._mkdir(wd / "empty_ext")
cmd2 = G.gorca_cmd(BIN, ssip2.path, empty2, ["--impersonate-orca"])
sock2 = wd / "notify.sock"
lsn2 = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
lsn2.bind(str(sock2)); lsn2.settimeout(0.02)
env2 = dict(env); env2["NOTIFY_SOCKET"] = str(sock2)
p2 = subprocess.Popen(cmd2, env=env2, stdout=open(wd / "daemon.log", "wb"), stderr=subprocess.STDOUT,
                      start_new_session=True)
t0 = time.monotonic(); msgs2 = []
while time.monotonic() - t0 < 1.0:
    try:
        msgs2.append(lsn2.recv(4096).decode("utf-8", "replace").strip())
    except socket.timeout:
        continue
p2.send_signal(signal.SIGTERM)
try:
    rc2 = p2.wait(timeout=5.0)
except subprocess.TimeoutExpired:
    p2.kill(); rc2 = p2.wait(timeout=3.0)
lsn2.close()
OUT["B2"] = {"rc": rc2, "msgs": msgs2, "watchdog_count": sum(1 for m in msgs2 if m == "WATCHDOG=1")}
log(json.dumps(OUT["B2"]))

# ---------------------------------------------------------------------------
# C: in-daemon chord: gorca+ctrl+d (diagnostics) and gorca+ctrl+shift+d in NORMAL mode
log("=== C: in-daemon chords (normal mode) ===")
wd = G.new_workdir("revprobeC")
env = G.private_env(wd)
shim = G._mkdir(wd / "bin")
slog = wd / "systemctl.log"
sc = shim / "systemctl"
sc.write_text(f'#!/bin/sh\necho "$*" >> "{slog}"\nexit 0\n', encoding="utf-8")
sc.chmod(0o755)
env["PATH"] = f"{shim}:{env.get('PATH', '/usr/bin:/bin')}"
ssipc = G.SsipMock(wd / "speechd.sock")
ec = G._mkdir(wd / "empty_ext")
cmdC = G.gorca_cmd(BIN, ssipc.path, ec, ["--impersonate-orca"])
fm = subprocess.Popen(["/usr/bin/python3", "<repo>/tests/harness/fake_mutter.py"],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                      text=True, bufsize=1)
ready_line = fm.stdout.readline()
log("fake_mutter:", ready_line.strip())


def fmcmd(c):
    fm.stdin.write(json.dumps(c) + "\n"); fm.stdin.flush()
    while True:
        raw = fm.stdout.readline()
        if not raw:
            raise RuntimeError("fake_mutter stdout closed")
        o = json.loads(raw)
        if o.get("event") == "reply" and o.get("id") == c.get("id"):
            return o


glog = open(wd / "gorca.log", "wb")
gp = subprocess.Popen(cmdC, env=env, stdout=glog, stderr=subprocess.STDOUT)
key_id = 0
t_ms = 200000


def send_key(code, sym, state, rel, dt=20):
    global key_id, t_ms
    key_id += 1
    t_ms += dt
    return fmcmd({"cmd": "key", "keycode": code, "keysym": sym, "unichar": sym if sym < 128 else 0,
                  "state": state, "released": rel, "time_ms": t_ms, "id": key_id})


grabbed = False
for _ in range(80):
    time.sleep(0.05)
    stt = fmcmd({"cmd": "stats", "id": 900001})
    gs = fmcmd({"cmd": "grab_state", "id": 900002})
    if stt.get("watchers", 0) > 0 and gs.get("n_modifiers", 0) >= 3:
        grabbed = True
        break
log("grabbed:", grabbed)
# gorca+ctrl+d: Ctrl down, Insert down, d down/up, Insert up, Ctrl up
for code, sym, state, rel in [
    (37, 0xFFE3, 4, False), (118, 0xFF63, 4, False), (40, 0x64, 4, False),
    (40, 0x64, 4, True), (118, 0xFF63, 4, True), (37, 0xFFE3, 0, True),
]:
    send_key(code, sym, state, rel)
spoke_diag = G.wait_until(lambda: any("diagnostic" in t.lower() for _, t in ssipc.speaks_since(0)), 12.0)
speaks1 = [t for _, t in ssipc.speaks_since(0)]
diag_files = sorted((G.state_dir(wd) / "diag").glob("gorca-diagnostics-*.tar.zst")) if (G.state_dir(wd) / "diag").is_dir() else []
diag_info = {"spoke": spoke_diag, "speaks": speaks1, "files": [f.name for f in diag_files]}
if diag_files:
    _, e3 = extract(diag_files[-1])
    diag_info["entries"] = sorted(e3)
    diag_info["manifest"] = e3.get("manifest.toml", b"").decode("utf-8", "replace")[:500]
    diag_info["presentation_log"] = e3.get("presentation.log", b"").decode("utf-8", "replace")[:300]
    diag_info["bundle_mode"] = mode(diag_files[-1])
    diag_info["diag_dir_mode"] = mode(diag_files[-1].parent)
OUT["C_diag"] = diag_info
log(json.dumps(OUT["C_diag"], indent=2))

# Now the leave chord in NORMAL mode: Ctrl down, Shift down, Insert down, d down/up, Insert up,
# Shift up, Ctrl up.
for code, sym, state, rel in [
    (37, 0xFFE3, 4, False), (50, 0xFFE1, 5, False), (118, 0xFF63, 5, False), (40, 0x64, 5, False),
    (40, 0x64, 5, True), (118, 0xFF63, 5, True), (50, 0xFFE1, 4, True), (37, 0xFFE3, 0, True),
]:
    send_key(code, sym, state, rel)
try:
    rcC = gp.wait(timeout=7.0)
except subprocess.TimeoutExpired:
    rcC = None
lines3 = slog.read_text().splitlines() if slog.exists() else []
recC = G.parse_toml(G.state_dir(wd) / "session.toml")
speaksC = [t for _, t in ssipc.speaks_since(0)]
OUT["C_leave_normal"] = {
    "rc": rcC, "systemctl": lines3, "speaks": speaksC, "session": recC,
    "spoke_leaving_safe_mode": any("leaving safe mode" in t.lower() for t in speaksC),
}
log(json.dumps(OUT["C_leave_normal"], indent=2))

# cleanup only our own processes
if gp.poll() is None:
    gp.terminate()
    try:
        gp.wait(timeout=3.0)
    except subprocess.TimeoutExpired:
        gp.kill(); gp.wait(timeout=2.0)
glog.close()
try:
    fm.stdin.close()
except OSError:
    pass
try:
    fm.wait(timeout=2.0)
except subprocess.TimeoutExpired:
    fm.kill(); fm.wait(timeout=2.0)
ssipc.close()

(PROBE / "probes.json").write_text(json.dumps(OUT, indent=2, default=str) + "\n")
log("=== DONE ===")
