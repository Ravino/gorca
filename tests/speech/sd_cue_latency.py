#!/usr/bin/python3
"""Speech-dispatcher cue priority check (ADR-0033 S-1) against a real server.

Run inside tools/private-session.sh (see tests/speech/run_sd_cues.sh). This starts its own
speech-dispatcher 0.12 with a private socket/config/log and the ALSA `null` device, and uses the
generic module with a 2 s `sleep 2` synth command so speech lasts long enough to observe the
queue. That module is deliberately NOT on gorca's allowlist; the probe sends raw SSIP lines to
compare the old wire order (cue inherits the speech priority) with the fixed one (cue at
`notification` priority with a short stock icon). The Rust client path against `sd_espeak-ng` is
covered by crates/gorca-speech-ssip/tests/private_sd.rs.

Prints the measured delays from STOP to the next utterance's `701 BEGIN`, plus the cue events,
and exits non-zero if the fixed sequence does not keep next speech close to immediate.
"""

import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

ICON_DIR = "/usr/share/sounds/sound-icons"


class Ssip:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.connect(path)
        self.events = []
        self.lock = threading.Lock()
        self.cur = None
        self.stop = False
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()
        self.send("SET self CLIENT_NAME gorca:main:main")
        self.send("SET self NOTIFICATION all on")
        self.wait_event("208", timeout=2.0)
        self.wait_event("220", timeout=2.0)

    def send(self, line):
        self.s.sendall((line + "\r\n").encode())

    def speak(self, text, prio):
        since = time.monotonic()
        self.send(f"SET self PRIORITY {prio}")
        self.send("SPEAK")
        self.wait_event("230", since=since, timeout=2.0)
        before = self._count()
        self.send(text)
        self.send(".")
        return self._wait_new_225(before)

    def cue(self, name, prio):
        self.send(f"SET self PRIORITY {prio}")
        before = self._count()
        self.send(f"SOUND_ICON {name}")
        return self._wait_new_225(before)

    def _count(self):
        with self.lock:
            return len(self.events)

    def _wait_new_225(self, before, timeout=2.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            with self.lock:
                for ts, code, mid, text in self.events[before:]:
                    if code == "225" and mid is not None:
                        return mid, ts
            time.sleep(0.002)
        raise RuntimeError(f"no 225 after index {before}")

    def wait_event(self, code, mid=None, text=None, since=0.0, timeout=5.0):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            with self.lock:
                for ts, c, i, t in self.events:
                    if (
                        ts >= since
                        and c == code
                        and (mid is None or i == mid)
                        and (text is None or t == text)
                    ):
                        return ts, i, t
            time.sleep(0.002)
        raise TimeoutError(f"no {code} mid={mid} text={text} after {since}")

    def _read(self):
        buf = b""
        self.s.settimeout(0.05)
        while not self.stop:
            try:
                data = self.s.recv(4096)
                if not data:
                    break
                buf += data
                while b"\n" in buf:
                    raw, buf = buf.split(b"\n", 1)
                    self._line(raw.decode(errors="replace").rstrip("\r"))
            except socket.timeout:
                pass
            except OSError:
                break

    def _line(self, line):
        ts = time.monotonic()
        m = re.match(r"^(\d{3})-(\d+)$", line)
        if m:
            if self.cur is None:
                self.cur = (m.group(1), int(m.group(2)))
            return
        m = re.match(r"^(\d{3})\s+(.*)$", line)
        if m:
            code, text = m.group(1), m.group(2)
            mid = self.cur[1] if self.cur and self.cur[0] == code else None
            self.cur = None
            with self.lock:
                self.events.append((ts, code, mid, text))

    def close(self):
        self.stop = True
        try:
            self.send("QUIT")
        except OSError:
            pass
        try:
            self.s.close()
        except OSError:
            pass


class Sd:
    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="sd-cue-")
        cfg = os.path.join(self.dir, "cfg")
        mods = os.path.join(cfg, "modules")
        self.log = os.path.join(self.dir, "log")
        os.makedirs(mods)
        os.makedirs(self.log)
        self.sock = os.path.join(self.dir, "sd.sock")
        with open(os.path.join(cfg, "speechd.conf"), "w") as f:
            f.write(
                f"LogLevel 3\nLogDir \"{self.log}\"\n"
                "AudioOutputMethod \"alsa\"\nAudioALSADevice \"null\"\n"
                "AddModule \"gen\" \"sd_generic\" \"gen.conf\"\n"
                "DefaultModule gen\nDisableAutoSpawn\n"
            )
        with open(os.path.join(mods, "gen.conf"), "w") as f:
            # `$DATA` must appear in the synth command: the generic module substitutes it and
            # waits for the child; a command that ignores `$DATA` completes at once.
            f.write(
                "Debug 1\n"
                "GenericExecuteSynth \"printf %s '$DATA' >/dev/null; sleep 2\"\n"
                f"GenericSoundIconFolder \"{ICON_DIR}/\"\n"
                "AddVoice \"en\" \"MALE1\" \"v\"\nDefaultVoice \"v\"\n"
                "GenericLanguage \"en\" \"en\"\n"
                "GenericRateAdd 100\nGenericPitchAdd 100\n"
                "GenericRateMultiply 100\nGenericPitchMultiply 100\n"
            )
        self.proc = subprocess.Popen(
            [
                "/usr/bin/speech-dispatcher",
                "-s",
                "-t",
                "0",
                "-S",
                self.sock,
                "-C",
                cfg,
                "-L",
                self.log,
                "-l",
                "3",
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        end = time.monotonic() + 5.0
        while time.monotonic() < end:
            if os.path.exists(self.sock):
                return
            if self.proc.poll() is not None:
                raise RuntimeError("speech-dispatcher exited during startup")
            time.sleep(0.02)
        raise RuntimeError("speech-dispatcher did not create its socket")

    def close(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=2.0)
        shutil.rmtree(self.dir, ignore_errors=True)


LONG = "one two three four five six seven eight nine ten eleven twelve"


def measure(label, cue_at_notification, cue_icon):
    sd = Sd()
    c = None
    try:
        c = Ssip(sd.sock)
        first_id, _ = c.speak(LONG, "important")
        c.wait_event("701", mid=first_id, text="BEGIN", timeout=3.0)
        time.sleep(0.2)
        # Old wire (S-1 defect): SOUND_ICON inherits `important` (or no priority set).
        # Fixed wire: SET PRIORITY notification + the short stock icon.
        if cue_at_notification:
            cue_id, _ = c.cue(cue_icon, "notification")
        else:
            c.send("SET self PRIORITY important")
            before = c._count()
            c.send(f"SOUND_ICON {cue_icon}")
            cue_id, _ = c._wait_new_225(before)
        time.sleep(0.2)
        stop_at = time.monotonic()
        c.send("STOP self")
        next_id, _ = c.speak("next", "important")
        next_begin, _, _ = c.wait_event(
            "701", mid=next_id, text="BEGIN", since=stop_at, timeout=5.0
        )
        delay_ms = (next_begin - stop_at) * 1000.0
        cue_begin = None
        cue_end = None
        with c.lock:
            for ts, code, mid, text in c.events:
                if mid == cue_id and code == "701" and text == "BEGIN":
                    cue_begin = ts - stop_at
                if mid == cue_id and code == "702" and text == "END":
                    cue_end = ts - stop_at
        print(
            f"{label}: next_speech_delay_ms={delay_ms:.1f} "
            f"cue_begin_after_stop_ms="
            f"{None if cue_begin is None else round(cue_begin * 1000.0, 1)} "
            f"cue_end_after_stop_ms="
            f"{None if cue_end is None else round(cue_end * 1000.0, 1)}"
        )
        return {"delay_ms": delay_ms, "cue_begin": cue_begin, "cue_end": cue_end}
    finally:
        if c is not None:
            c.close()
        sd.close()


def main():
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1":
        sys.exit(
            "sd_cue_latency.py: refusing to run outside tools/private-session.sh "
            "(use tests/speech/run_sd_cues.sh)"
        )
    long_icon = "end-of-line"
    short_icon = "percussion-12.wav"
    if not os.path.isfile(os.path.join(ICON_DIR, long_icon)):
        sys.exit(f"sd_cue_latency.py: {long_icon} is missing from {ICON_DIR}")
    if not os.path.isfile(os.path.join(ICON_DIR, short_icon)):
        sys.exit(f"sd_cue_latency.py: {short_icon} is missing from {ICON_DIR}")
    old = measure("before (important + long end-of-line)", False, long_icon)
    new = measure("after (notification + short percussion-12.wav)", True, short_icon)
    if not (old["delay_ms"] > 1000.0):
        sys.exit(f"before-wire measurement did not show the queued-cue defect: {old}")
    if not (new["delay_ms"] < 250.0):
        sys.exit(f"after-wire measurement still delays speech: {new}")
    if not (new["delay_ms"] * 3.0 < old["delay_ms"]):
        sys.exit(f"expected a large latency drop: before={old} after={new}")
    print("PASS: the fixed speech-dispatcher wire keeps the next utterance immediate")


if __name__ == "__main__":
    main()
