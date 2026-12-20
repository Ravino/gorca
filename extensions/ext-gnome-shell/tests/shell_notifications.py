#!/usr/bin/python3
"""Private-headless-GNOME-Shell check for the M15a S-4 notification history source.

Run inside the private Shell world (never the live session):

    tests/shell/run_shell.sh -- /usr/bin/python3 \
        extensions/ext-gnome-shell/tests/shell_notifications.py OUTDIR /path/to/gorca

A real Shell banner is raised through org.freedesktop.Notifications, the built gorca daemon
(native ext-gnome-shell policy) reads it, `notifications.list` (bound here to gorca+F9 only in
the test config) opens the chooser: Escape closes and keeps the banner, Enter moves/dismisses it.
Output: OUTDIR/s4-shell.json, OUTDIR/daemon.log. Exit 1 on a failed expectation.
"""
import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tests", "shell"))
import probe_shell as P  # noqa: E402  (refuses to run outside a private session)

KEY_INSERT, KEY_F9, KEY_ENTER, KEY_ESC = 110, 67, 28, 1


class Ssip:
    """Minimal SSIP server: records spoken texts and completes short utterances."""

    def __init__(self, path):
        self.path = path
        self.events = []
        self.lock = threading.Lock()
        self.n = 0
        if os.path.exists(path):
            os.unlink(path)
        self.srv = socket.socket(socket.AF_UNIX)
        self.srv.bind(path)
        self.srv.listen(8)
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                c, _ = self.srv.accept()
            except OSError:
                return
            threading.Thread(target=self.serve, args=(c,), daemon=True).start()

    def log(self, text):
        with self.lock:
            self.events.append((time.monotonic(), text))

    def serve(self, c):
        f = c.makefile("rwb", buffering=0)
        wl = threading.Lock()
        data = None
        notify = [False]

        def send(b):
            with wl:
                f.write(b)

        def event(code, mid, word):
            send(("%d-%d\r\n%d-1\r\n%d %s\r\n" % (code, mid, code, code, word)).encode())

        def speak_done(mid):
            # A short utterance: BEGIN at once, END 120 ms later (the daemon waits for them).
            if notify[0]:
                event(701, mid, "BEGIN")
                time.sleep(0.12)
                event(702, mid, "END")

        for raw in f:
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            if data is not None:
                if line == ".":
                    self.n += 1
                    mid = self.n
                    self.log("\n".join(data))
                    send(b"225-%d\r\n225 OK MESSAGE QUEUED\r\n" % mid)
                    threading.Thread(target=speak_done, args=(mid,), daemon=True).start()
                    data = None
                else:
                    data.append(line)
                continue
            cmd = line.split(" ")[0].upper()
            try:
                if cmd == "SPEAK":
                    data = []
                    send(b"230 OK RECEIVING DATA\r\n")
                elif cmd in ("STOP", "CANCEL"):
                    send(b"210 OK STOPPED\r\n")
                elif cmd in ("CHAR", "KEY"):
                    self.n += 1
                    self.log(line.split(" ", 1)[1] if " " in line else "")
                    send(b"225-%d\r\n225 OK MESSAGE QUEUED\r\n" % self.n)
                elif cmd == "QUIT":
                    send(b"231 HAPPY HACKING\r\n")
                    return
                elif cmd == "SET" and "NOTIFICATION" in line.upper():
                    notify[0] = line.upper().rstrip().endswith(" ON")
                    send(b"220 OK NOTIFICATION SET\r\n")
                else:
                    send(b"200 OK\r\n")
            except OSError:
                return

    def mark(self):
        with self.lock:
            return len(self.events)

    def speech_since(self, mark):
        with self.lock:
            return [t for (_, t) in self.events[mark:]]


class Rig:
    def __init__(self, out, gorca):
        self.out = out
        self.gorca = gorca
        self.t0 = time.monotonic()
        self.session = P.Peer(P.SESSION)
        self.rd = None
        self.ssip = Ssip(os.path.join(out, "ssip.sock"))
        self.daemon = None
        self.facts = {}

    def start_daemon(self):
        cfg = os.path.join(self.out, "gorca.toml")
        with open(cfg, "w") as f:
            f.write('schema = 5\n\n[keymap.global]\n"gorca+F9" = "notifications.list"\n')
        log = open(os.path.join(self.out, "daemon.log"), "wb")
        env = dict(os.environ, GORCA_LOG=os.environ.get("S4_LOG", "warn,gorca_core::present=info"),
                   NO_COLOR="1")
        argv = [self.gorca, "--speech=ssip", "--ssip-socket=" + self.ssip.path,
                "--impersonate-orca", "--no-pointer", "--no-probe", "--config=" + cfg]
        ext_dir = os.environ.get("S4_EXT_DIR")
        if ext_dir:
            # The WASM path: load the built components instead of the native fallback.
            argv += ["--ext-dir=" + ext_dir]
        else:
            argv += ["--shell-policy=native"]
        self.daemon = subprocess.Popen(
            argv, env=env, stdout=log, stderr=log, stdin=subprocess.DEVNULL,
            start_new_session=True)

    def rd_start(self):
        r = self.session.call("org.gnome.Mutter.RemoteDesktop", "/org/gnome/Mutter/RemoteDesktop",
                              "org.gnome.Mutter.RemoteDesktop", "CreateSession")
        if P.iserr(r):
            sys.exit("RemoteDesktop CreateSession failed: %r" % (r,))
        self.rd = r[0]
        s = self.session.call("org.gnome.Mutter.RemoteDesktop", self.rd,
                              "org.gnome.Mutter.RemoteDesktop.Session", "Start")
        if P.iserr(s):
            sys.exit("RemoteDesktop Start failed: %r" % (s,))

    def key(self, code, down):
        self.session.call("org.gnome.Mutter.RemoteDesktop", self.rd,
                          "org.gnome.Mutter.RemoteDesktop.Session",
                          "NotifyKeyboardKeycode", (code, down), "(ub)")

    def tap(self, *codes, gap=0.04):
        for c in codes:
            self.key(c, True)
            time.sleep(gap)
        for c in reversed(codes):
            self.key(c, False)
            time.sleep(gap)

    def eval(self, js):
        r = self.session.call("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell", "Eval",
                              (js,), "(s)", 5000)
        return r[1] if r and r[0] is True else r

    def notify(self, summary, body):
        return self.session.call(
            "org.freedesktop.Notifications", "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications", "Notify",
            ("probe-app", 0, "dialog-information", summary, body, [], {}, 8000),
            "(susssasa{sv}i)")

    def speak(self, mark, wait=3.0):
        time.sleep(wait)
        return self.ssip.speech_since(mark)

    def wait_speech(self, mark, needle, timeout):
        """Poll the SSIP log until `needle` appears (or the timeout ends)."""
        end = time.monotonic() + timeout
        while True:
            got = self.ssip.speech_since(mark)
            if any(needle in t.lower() for t in got) or time.monotonic() >= end:
                return got
            time.sleep(0.1)

    def stop(self):
        if self.daemon is not None and self.daemon.poll() is None:
            try:
                os.killpg(self.daemon.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                self.daemon.wait(timeout=5)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(self.daemon.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass


def main():
    out = os.path.abspath(sys.argv[1])
    gorca = os.path.abspath(sys.argv[2])
    os.makedirs(out, exist_ok=True)
    rig = Rig(out, gorca)
    checks = []
    try:
        rig.start_daemon()
        time.sleep(3.0)
        rig.rd_start()
        rig.eval("Main.overview.hide(); 1")
        time.sleep(1.0)
        rig.tap(29)  # a lone Control press: user activity (a lone Shift tap toggles speech pause)
        # Let the Shell's AT-SPI registration and the daemon's first tree read settle before the
        # banner appears.
        time.sleep(8.0)

        mark = rig.ssip.mark()
        t_notify = time.monotonic()
        r = rig.notify("Build finished", "All 12 tests passed")
        banner_speech = rig.wait_speech(mark, "build finished", 7.5)
        banner_at_ms = round((time.monotonic() - t_notify) * 1000.0, 1)
        checks.append({"name": "banner read", "speech": banner_speech,
                       "ms": banner_at_ms,
                       "ok": any("build finished" in t.lower() for t in banner_speech)})

        # Open the chooser.
        mark = rig.ssip.mark()
        rig.tap(KEY_INSERT, KEY_F9)
        speech = rig.wait_speech(mark, "notifications", 4.0)
        checks.append({"name": "banner in chooser", "speech": speech,
                       "ok": any("notifications" in t.lower() for t in speech)
                       and any("build finished" in t.lower() for t in speech)})

        # Escape closes and keeps the record.
        rig.tap(KEY_ESC)
        time.sleep(1.0)
        mark = rig.ssip.mark()
        rig.tap(KEY_INSERT, KEY_F9)
        speech = rig.wait_speech(mark, "build finished", 4.0)
        checks.append({"name": "escape keeps the banner", "speech": speech,
                       "ok": any("build finished" in t.lower() for t in speech)})

        # Enter moves to the app and dismisses the record.
        mark = rig.ssip.mark()
        rig.tap(KEY_ENTER)
        enter_speech = rig.speak(mark, 1.5)
        mark = rig.ssip.mark()
        rig.tap(KEY_INSERT, KEY_F9)
        speech = rig.wait_speech(mark, "notifications", 4.0)
        if not speech:
            speech = rig.speak(mark, 1.0)
        checks.append({"name": "enter dismisses the banner", "speech": speech,
                       "enter_speech": enter_speech,
                       "ok": not any("build finished" in t.lower() for t in speech)})
        checks.append({"name": "daemon alive", "ok": rig.daemon.poll() is None})
    finally:
        rig.stop()
    result = {"checks": checks, "ok": all(c["ok"] for c in checks),
              "notify": r if "r" in locals() else None,
              "ssip": [[round(t - rig.t0, 2), x] for (t, x) in rig.ssip.events]}
    with open(os.path.join(out, "s4-shell.json"), "w") as f:
        json.dump(result, f, indent=1)
    for c in checks:
        print("S4 %-26s %s %r" % (c["name"], "PASS" if c["ok"] else "FAIL", c.get("speech")),
              file=sys.stderr, flush=True)
    print("S4: %d/%d checks passed" % (sum(1 for c in checks if c["ok"]), len(checks)),
          file=sys.stderr, flush=True)
    sys.exit(0 if result["ok"] else 1)


if __name__ == "__main__":
    main()
