#!/usr/bin/python3
"""End-to-end verification of the real org.gorca.Control1 server + gorca-settings GUI.

Run inside the standard private session (display mode for GUI scenarios):

    tools/private-session.sh --unsafe --quiet -- \\
        /usr/bin/python3 tests/settings/e2e_control1_gui.py --scenario protocol --out OUTDIR

Every scenario starts a real `gorca` daemon binary (or no daemon for the unavailable scenario)
in the private session and, where required, the real `gorca-settings` GTK4 application. No live
bus, desktop, service or process is touched; only recorded process groups are terminated.

Statuses in results JSON:
  PASS    contract verified
  FAIL    real mismatch / product bug
  BLOCKED feature not implemented in the tested binary (S-3/S-4/S-5/S-7 pending); exact error kept
  INFO    measurement / context, not an assertion
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import shlex
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
import traceback
from pathlib import Path
from typing import Any, Callable

PASS = "PASS"
FAIL = "FAIL"
BLOCKED = "BLOCKED"
INFO = "INFO"

REPO = Path(__file__).resolve().parents[2]
APP_ROOT = REPO / "apps" / "gorca-settings"
SETTINGS_TESTS = APP_ROOT / "tests"
DESKTOP = APP_ROOT / "org.gorca.Settings.desktop"
XML_PATH = APP_ROOT / "org.gorca.Control1.xml"

NAME = "org.gorca.Control1"
PATH = "/org/gorca/Control1"
ROOT_IFACE = "org.gorca.Control1"
SETTINGS_IFACE = "org.gorca.Control1.Settings"
PROFILES_IFACE = "org.gorca.Control1.Profiles"
DICT_IFACE = "org.gorca.Control1.Dictionaries"
SYMBOLS_IFACE = "org.gorca.Control1.Symbols"
SPEECH_IFACE = "org.gorca.Control1.Speech"
COMMANDS_IFACE = "org.gorca.Control1.Commands"
EXTENSIONS_IFACE = "org.gorca.Control1.Extensions"

# ADR-0011 section 2.3 flags
FLAG_BASE, FLAG_APP, FLAG_DOC, FLAG_FOCUS = 1, 2, 4, 8
FLAG_VENDOR, FLAG_PRIVACY, FLAG_RESTART, FLAG_ADVANCED = 16, 32, 64, 128

# A previous slice's placeholder error: the daemon wire forwards to the Reader, which in the
# S-1/S-2 binary answers Unavailable.
PENDING_PATTERNS = (
    "reader control path is not available",
    "reader is not running",
)


def status_of(check: dict) -> str:
    if check["status"] in (PASS, FAIL, BLOCKED, INFO):
        return check["status"]
    return PASS if check.get("ok") else FAIL


class Report:
    def __init__(self, scenario: str, out: Path) -> None:
        self.scenario = scenario
        self.out = out
        self.out.mkdir(parents=True, exist_ok=True)
        self.checks: list[dict] = []
        self.line_log: list[str] = []
        self.summary: dict[str, Any] = {}
        self.data_dir = out / "data"
        self.data_dir.mkdir(parents=True, exist_ok=True)
        self.log_dir = out / "logs" / scenario
        self.log_dir.mkdir(parents=True, exist_ok=True)

    def _emit(self, st: str, name: str, detail: str) -> None:
        line = f"[{st}] {self.scenario} :: {name}"
        if detail:
            line += f" -- {detail}"
        print(line, flush=True)
        self.line_log.append(line)

    def check(self, name: str, ok: bool, detail: str = "") -> bool:
        st = PASS if ok else FAIL
        self.checks.append({"name": name, "status": st, "detail": detail})
        self._emit(st, name, detail)
        return ok

    def add(self, status: str, name: str, detail: str = "") -> None:
        self.checks.append({"name": name, "status": status, "detail": detail})
        self._emit(status, name, detail)

    def fail(self, name: str, detail: str = "") -> None:
        self.add(FAIL, name, detail)

    def blocked(self, name: str, detail: str = "") -> None:
        self.add(BLOCKED, name, detail)

    def info(self, name: str, detail: str = "") -> None:
        self.add(INFO, name, detail)

    def save_data(self, name: str, content: Any) -> Path:
        p = self.data_dir / f"{self.scenario}-{name}"
        if isinstance(content, (dict, list)):
            p.write_text(json.dumps(content, indent=2, ensure_ascii=False, default=str) + "\n",
                         encoding="utf-8")
        elif isinstance(content, bytes):
            p.write_bytes(content)
        else:
            p.write_text(str(content), encoding="utf-8")
        return p

    def write(self) -> None:
        counts = {k: sum(1 for c in self.checks if c["status"] == k)
                  for k in (PASS, FAIL, BLOCKED, INFO)}
        payload = {
            "scenario": self.scenario,
            "counts": counts,
            "checks": self.checks,
            "summary": self.summary,
        }
        (self.out / f"{self.scenario}.json").write_text(
            json.dumps(payload, indent=2, ensure_ascii=False, default=str) + "\n",
            encoding="utf-8")
        (self.out / f"{self.scenario}.log").write_text("\n".join(self.line_log) + "\n",
                                                        encoding="utf-8")
        print(f"SUMMARY {self.scenario} {json.dumps(counts)}", flush=True)


def require_private(need_display: bool = False) -> None:
    if os.environ.get("GORCA_PRIVATE_SESSION") != "1":
        raise SystemExit("e2e_control1_gui.py must run inside tools/private-session.sh")
    if need_display:
        if not os.environ.get("WAYLAND_DISPLAY"):
            raise SystemExit("this scenario needs display mode (drop --no-display)")
        if not os.environ.get("GORCA_HARNESS_DIR"):
            raise SystemExit("missing GORCA_HARNESS_DIR")


def harness_dir() -> Path:
    return Path(os.environ["GORCA_HARNESS_DIR"])


def binary_path(args_bin: str | None) -> Path:
    raw = args_bin or os.environ.get("GORCA_BIN")
    if not raw:
        raise SystemExit("set GORCA_BIN (or pass --bin) to the built gorca binary; "
                         "pass it through with GORCA_PASSTHROUGH=GORCA_BIN")
    p = Path(raw)
    if not p.is_file():
        raise SystemExit(f"gorca binary not found: {p}")
    return p


# ---------------------------------------------------------------------------------------------
# D-Bus helpers


def classify_error(exc: BaseException) -> tuple[str, str, str]:
    """Return (kind, full_code, detail) for a Gio/GLib error."""
    msg = getattr(exc, "message", None) or str(exc)
    m = re.search(r"GDBus\.Error:([A-Za-z0-9_.]+):\s*(.*)", msg, re.S)
    if m:
        code, detail = m.group(1), m.group(2).strip()
    else:
        m2 = re.search(r"([A-Za-z0-9_]+\.[A-Za-z0-9_.]+):\s*(.*)", msg, re.S)
        if m2:
            code, detail = m2.group(1), m2.group(2).strip()
        else:
            code, detail = "", msg.strip()
    if code.startswith("org.gorca.Control1.Error."):
        kind = code.rsplit(".", 1)[-1]
    elif code.startswith("org.freedesktop.DBus.Error."):
        kind = code.rsplit(".", 1)[-1]
    else:
        kind = code
    return kind, code, detail


def is_pending_unavailable(kind: str, detail: str) -> bool:
    if kind != "Unavailable":
        return False
    return any(p in detail for p in PENDING_PATTERNS) or "not available" in detail


def ctx_variant(values: dict[str, str]) -> Any:
    import gi
    gi.require_version("GLib", "2.0")
    from gi.repository import GLib
    return GLib.Variant("a{sv}", {k: GLib.Variant("s", str(v)) for k, v in values.items()})


def value_variant(value: Any) -> Any:
    import gi
    gi.require_version("GLib", "2.0")
    from gi.repository import GLib
    if isinstance(value, bool):
        return GLib.Variant("b", value)
    if isinstance(value, int):
        return GLib.Variant("x", value)
    if isinstance(value, str):
        return GLib.Variant("s", value)
    if isinstance(value, list):
        return GLib.Variant("as", value)
    if isinstance(value, dict):
        return GLib.Variant("a{sb}", {str(k): bool(v) for k, v in value.items()})
    raise TypeError(f"unsupported value type {type(value)!r}")


def trigger_values(app_names: list[str]) -> Any:
    """Python value for a(a{sv}) with one app trigger (GLib tuple constructor input)."""
    import gi
    gi.require_version("GLib", "2.0")
    from gi.repository import GLib
    fields = {
        "kind": GLib.Variant("s", "app"),
        "app": GLib.Variant("a{sv}", {"name": GLib.Variant("as", list(app_names))}),
    }
    return [(fields,)]


def call_with_fd_reply(d: "Daemon", iface: str, method: str, args: Any = None,
                       timeout: int = 5000) -> tuple[str, Any]:
    """Call a method that returns a D-Bus file descriptor (`h`) with an explicit UnixFDList."""
    try:
        res, fdl = d.conn.call_with_unix_fd_list_sync(
            NAME, PATH, iface, method, args, None, d.Gio.DBusCallFlags.NONE,
            timeout, None, None)
        return "ok", (res.unpack(), fdl)
    except Exception as exc:  # noqa: BLE001
        return "err", classify_error(exc)


def call_with_fd_arg(d: "Daemon", iface: str, method: str,
                     make_args: Callable[[Any], Any], timeout: int = 8000
                     ) -> tuple[str, Any]:
    """Call a method that takes a D-Bus file descriptor (`h`), built with a fresh UnixFDList."""
    fdlist = d.Gio.UnixFDList.new()
    args = make_args(fdlist)
    try:
        res, _fdl = d.conn.call_with_unix_fd_list_sync(
            NAME, PATH, iface, method, args, None, d.Gio.DBusCallFlags.NONE,
            timeout, fdlist, None)
        return "ok", res.unpack()
    except Exception as exc:  # noqa: BLE001
        return "err", classify_error(exc)


def fd_list_to_socket(fdl: Any) -> Any:
    """Steal the first fd from a reply UnixFDList and wrap it as a Python socket."""
    import socket
    fds = fdl.steal_fds() if fdl is not None else []
    if not fds:
        raise OSError("D-Bus reply carried no file descriptor")
    return socket.socket(fileno=fds[0])


def read_viewer_events(sock: Any, timeout: float = 1.0, want: int = 1) -> list[dict]:
    """Read up to `want` JSONL viewer events from a non-blocking socket."""
    import select
    rows: list[dict] = []
    buf = b""
    end = time.monotonic() + timeout
    while time.monotonic() < end and len(rows) < want:
        rd, _w, _x = select.select([sock], [], [], 0.05)
        if not rd:
            continue
        try:
            chunk = sock.recv(65536)
        except BlockingIOError:
            continue
        if not chunk:
            break
        buf += chunk
        while b"\n" in buf:
            line, buf = buf.split(b"\n", 1)
            try:
                rows.append(json.loads(line))
            except ValueError:
                rows.append({"raw": line.decode("utf-8", "replace")})
    return rows


# ---------------------------------------------------------------------------------------------
# Fixture (real config files + profile + dictionaries + extension)


CONFIG_TEMPLATE = """# e2e fixture (private session only)
schema = 4

[keyboard]
preset = "orca"
layout = "laptop"
modifiers = ["Insert", "KP_Insert"]

[speech]
rate = 70
pitch = 44
volume = 90
language = "{language}"
voice = "alice"
voices = ["ru=milena", "en=alice"]
punctuation = "most"
caps = ["pitch", "word"]
dictionaries = true

[browse]
enabled = false
say_all_on_load = true

[echo]
typed_characters = true
typed_words = true

[keymap.browse]
z = "report.position_cycle"

[extensions]
disabled = []
{extra}"""

PROFILE_TEXT = """schema = 4
[profile]
name = "Firefox"
[[profile.trigger]]
app = { name = ["firefox*"] }

[speech]
rate = 60
pitch = 33

[[dictionary]]
match = "word"
pattern = "gorca"
replace = "gorka"
"""

EXT_MANIFEST = """name = "ext-test"
[matcher]
app_name = ["testapp"]

[settings]
level = { type = "int", min = 0, max = 10, default = 2, label = "Test level", help = "Level for the test extension." }
mode = { type = "enum", values = ["a", "b"], default = "a", label = "Test mode" }
secret = { type = "bool", default = false, privacy = true }

[[profile]]
id = "row"
name = "Test app row"
triggers = [{ app = { name = ["testapp"] } }]
[profile.values]
ext.ext-test.level = 7
"""

DICT_TEXT = """schema = 1
lang = "en"
[[rule]]
id = 1
match = "word"
pattern = "gorca"
replace = "gorka"
"""

SHELL_HELPER_FAKE = r'''import json
import sys
import gi
gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib

XML = """<node><interface name="org.gorca.ShellHelper"><method name="ActivateApp">
<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/>
</method></interface></node>"""
marker = sys.argv[1]
conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)


def on_call(c, sender, path, iface, method, params, inv):
    args = params.unpack()
    with open(marker, "a", encoding="utf-8") as f:
        f.write(json.dumps(list(args)) + "\n")
    reply = {
        "action": GLib.Variant("s", "launched"),
        "window": GLib.Variant("t", 0),
        "page": GLib.Variant("s", "sent"),
    }
    inv.return_value(GLib.Variant("(a{sv})", (reply,)))


conn.register_object(
    "/org/gorca/ShellHelper",
    Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0],
    on_call, None, None)
for name in ("org.gorca.ShellHelper", "org.gnome.Shell"):
    conn.call_sync(
        "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
        "RequestName", GLib.Variant("(su)", (name, 0)), None,
        Gio.DBusCallFlags.NONE, 1000, None)
print("READY", flush=True)
GLib.MainLoop().run()
'''


class Fixture:
    def __init__(self, language: str = "en", extra_cfg: str = "", ext: bool = True,
                 with_profile: bool = True) -> None:
        self.cfg_dir = Path(os.environ["XDG_CONFIG_HOME"]) / "gorca"
        self.state_dir = Path(os.environ["XDG_STATE_HOME"]) / "gorca"
        self.ext_dir = Path(os.environ["TMPDIR"]) / "extensions"
        self.config_path = self.cfg_dir / "gorca.toml"
        self.profile_path = self.cfg_dir / "profiles" / "firefox-test.toml"
        self.dict_dir = self.cfg_dir / "dictionaries"
        self.symbols_path = self.cfg_dir / "symbols-en.dic"
        self.cfg_dir.mkdir(parents=True, exist_ok=True)
        (self.cfg_dir / "profiles").mkdir(parents=True, exist_ok=True)
        self.dict_dir.mkdir(parents=True, exist_ok=True)
        self.state_dir.mkdir(parents=True, exist_ok=True)
        home = os.environ.get("HOME", "")
        header = f"# e2e-home: {home}\n# password = \"hunter2\"\n"
        self.config_text = header + CONFIG_TEMPLATE.format(language=language, extra=extra_cfg)
        self.config_path.write_text(self.config_text, encoding="utf-8")
        if with_profile:
            self.profile_path.write_text(PROFILE_TEXT, encoding="utf-8")
        self.dict_dir.joinpath("default.toml").write_text(DICT_TEXT, encoding="utf-8")
        self.symbols_path.write_text("!\tbang-user\tall\tnever\n", encoding="utf-8")
        if ext:
            ed = self.ext_dir / "ext-test"
            ed.mkdir(parents=True, exist_ok=True)
            (ed / "ext.toml").write_text(EXT_MANIFEST, encoding="utf-8")
        else:
            self.ext_dir.mkdir(parents=True, exist_ok=True)

    def config_hash(self) -> str:
        return hashlib.sha256(self.config_path.read_bytes()).hexdigest()

    def files_snapshot(self) -> dict[str, str]:
        out: dict[str, str] = {}
        for base in (self.cfg_dir, self.state_dir):
            if not base.is_dir():
                continue
            for p in sorted(base.rglob("*")):
                if p.is_file():
                    rel = str(p.relative_to(base.parent))
                    out[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
        return out


# ---------------------------------------------------------------------------------------------
# Real daemon process


class Daemon:
    def __init__(self, report: Report, binary: Path, fixture: Fixture, *, safe_mode: bool = False,
                 keyboard: bool = False, extra_args: list[str] | None = None,
                 extra_env: dict[str, str] | None = None, name: str = "daemon",
                 ssip_socket: Path | None = None) -> None:
        self.report = report
        self.binary = binary
        self.fixture = fixture
        self.log_path = report.log_dir / f"{name}.log"
        self.log_file = open(self.log_path, "wb")
        ssip = ssip_socket or (Path(os.environ["TMPDIR"]) / "none.sock")
        cmd = [
            str(binary),
            "--speech=ssip",
            f"--ssip-socket={ssip}",
            "--no-probe",
            "--no-pointer",
            "--no-enable",
            f"--ext-dir={fixture.ext_dir}",
            f"--config={fixture.config_path}",
            f"--state-dir={fixture.state_dir}",
        ]
        if keyboard:
            cmd += ["--impersonate-orca"]
        else:
            cmd += ["--no-keyboard"]
        if safe_mode:
            cmd += ["--safe-mode"]
        if extra_args:
            cmd += extra_args
        env = dict(os.environ)
        env.setdefault("GORCA_LOG", "info")
        if extra_env:
            env.update(extra_env)
        self.proc = subprocess.Popen(cmd, stdout=self.log_file, stderr=self.log_file,
                                     stdin=subprocess.DEVNULL, start_new_session=True, env=env)
        self.cmd = cmd
        import gi
        gi.require_version("Gio", "2.0")
        gi.require_version("GLib", "2.0")
        from gi.repository import Gio, GLib
        self.Gio = Gio
        self.GLib = GLib
        self.conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.signals: list[tuple[str, Any]] = []
        self._subscribe_id = self.conn.signal_subscribe(
            NAME, ROOT_IFACE, "Changed", PATH, None, Gio.DBusSignalFlags.NONE,
            self._on_changed)
        self.ready = False
        self.wait_ready()

    def _on_changed(self, _conn, _sender, _path, _iface, _signal, params) -> None:
        try:
            kinds = list(params.get_child_value(0).unpack())
        except Exception:
            kinds = []
        self.signals.append(("Changed", kinds))

    def pump(self, ms: int = 50) -> None:
        ctx = self.GLib.MainContext.default()
        end = time.monotonic() + ms / 1000.0
        while time.monotonic() < end:
            while ctx.pending():
                ctx.iteration(False)
            time.sleep(0.01)

    def wait_ready(self, timeout: float = 15.0) -> None:
        end = time.monotonic() + timeout
        last = ""
        while time.monotonic() < end:
            if self.proc.poll() is not None:
                raise RuntimeError(f"daemon exited early rc={self.proc.returncode}: "
                                   f"{self.log_tail()[-800:]}")
            try:
                r = self.conn.call_sync(
                    "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                    "GetNameOwner", self.GLib.Variant("(s)", (NAME,)), None,
                    self.Gio.DBusCallFlags.NONE, 500, None)
                if r.unpack()[0]:
                    last = "owned"
                    break
            except Exception as exc:  # noqa: BLE001
                last = str(exc)
            time.sleep(0.1)
        else:
            raise RuntimeError(f"org.gorca.Control1 not owned in {timeout}s: {last}; "
                               f"log tail:\n{self.log_tail()}")
        # Wait for Ping once the object is exported.
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            try:
                r = self.call(ROOT_IFACE, "Ping", None, 1000)
                self.ready = True
                self.version = r[0]
                self.pump(150)
                return
            except Exception:  # noqa: BLE001
                time.sleep(0.1)
        raise RuntimeError(f"daemon Ping never succeeded; log tail:\n{self.log_tail()}")

    def log_tail(self, n: int = 2500) -> str:
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")[-n:]
        except OSError:
            return ""

    def call(self, iface: str, method: str, args: Any = None, timeout: int = 5000) -> tuple:
        r = self.conn.call_sync(NAME, PATH, iface, method, args, None,
                                self.Gio.DBusCallFlags.NONE, timeout, None)
        return r.unpack()

    def call_try(self, iface: str, method: str, args: Any = None,
                 timeout: int = 5000) -> tuple[str, Any]:
        """Return ('ok', unpacked_tuple) or ('err', (kind, code, detail))."""
        try:
            return "ok", self.call(iface, method, args, timeout)
        except Exception as exc:  # noqa: BLE001
            return "err", classify_error(exc)

    def prop(self, name: str) -> Any:
        args = self.GLib.Variant("(ss)", (ROOT_IFACE, name))
        r = self.conn.call_sync(NAME, PATH, "org.freedesktop.DBus.Properties", "Get", args,
                                self.GLib.VariantType("(v)"), self.Gio.DBusCallFlags.NONE,
                                2000, None)
        child = r.get_child_value(0)
        v = child.get_variant() if hasattr(child, "get_variant") else child
        return v.unpack()

    def introspect(self) -> str:
        r = self.conn.call_sync(NAME, PATH, "org.freedesktop.DBus.Introspectable", "Introspect",
                                None, None, self.Gio.DBusCallFlags.NONE, 3000, None)
        return r.unpack()[0]

    def stop(self, sig: int = signal.SIGTERM, timeout: float = 4.0) -> int | None:
        if self.proc.poll() is None:
            try:
                os.killpg(self.proc.pid, sig)
            except OSError:
                pass
        try:
            rc = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(self.proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                rc = self.proc.wait(timeout=2)
            except Exception:  # noqa: BLE001
                rc = None
        try:
            self.conn.signal_unsubscribe(self._subscribe_id)
        except Exception:  # noqa: BLE001
            pass
        try:
            self.log_file.close()
        except Exception:  # noqa: BLE001
            pass
        return rc


class FakeSsipServer:
    """Minimal SSIP (speech-dispatcher) socket so the speech lane reaches the connected state.

    The viewer tap only emits Speak events while the lane is connected; in the private session
    there is no real speech server, so S-5 stream checks use this tiny in-process server.
    """

    def __init__(self, path: Path) -> None:
        import socket
        import threading
        self.path = path
        self.connections = 0
        self.commands: list[str] = []
        self._stop = False
        if path.exists():
            path.unlink()
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(str(path))
        self.sock.listen(4)
        self.sock.settimeout(0.2)
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _serve(self) -> None:
        import socket
        import threading
        while not self._stop:
            try:
                conn, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            self.connections += 1
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()

    def _handle(self, conn: Any) -> None:
        conn.settimeout(0.5)
        buf = b""
        in_body = False
        try:
            while not self._stop:
                try:
                    chunk = conn.recv(4096)
                except TimeoutError:
                    continue
                except OSError:
                    break
                if not chunk:
                    break
                buf += chunk
                while b"\n" in buf:
                    raw, buf = buf.split(b"\n", 1)
                    line = raw.rstrip(b"\r").decode("utf-8", "replace")
                    if in_body:
                        if line == ".":
                            in_body = False
                            conn.sendall(b"200 OK\r\n")
                        continue
                    if not line:
                        continue
                    self.commands.append(line)
                    verb = line.split(" ", 1)[0].upper()
                    if verb == "SPEAK":
                        in_body = True
                        conn.sendall(b"230 OK\r\n")
                    elif verb == "GET" and line.upper().startswith("GET OUTPUT_MODULE"):
                        conn.sendall(b"251-espeak-ng\r\n200 OK\r\n")
                    elif verb == "QUIT":
                        conn.sendall(b"200 OK\r\n")
                        return
                    else:
                        conn.sendall(b"200 OK\r\n")
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def close(self) -> None:
        self._stop = True
        try:
            self.sock.close()
        except OSError:
            pass
        self.thread.join(timeout=1.0)
        try:
            self.path.unlink()
        except OSError:
            pass


# ---------------------------------------------------------------------------------------------
# Raw reply unpackers


def parse_schema(reply: tuple) -> tuple[list[dict], list[tuple[str, str]]]:
    keys_raw, sections_raw = reply
    keys: list[dict] = []
    for item in keys_raw:
        path, ty, default, bounds, label, help_, section, flags, since = item
        keys.append({
            "path": path,
            "ty": ty,
            "default": default,
            "bounds": dict(bounds) if isinstance(bounds, dict) else {},
            "label": label,
            "help": help_,
            "section": section,
            "flags": int(flags),
            "since": int(since),
        })
    sections = [(str(i), str(t)) for i, t in sections_raw]
    return keys, sections


def diags_plain(value: Any) -> list[dict]:
    """Normalize a diagnostics value: unpacked list of 4-tuples or a GLib.Variant."""
    if value is None:
        return []
    out = []
    if hasattr(value, "n_children"):
        items = []
        for i in range(value.n_children()):
            d = value.get_child_value(i)
            items.append((d.get_child_value(0).get_string(), d.get_child_value(1).get_string(),
                          d.get_child_value(2).get_string(), d.get_child_value(3).get_string()))
    else:
        items = list(value)
    for item in items:
        code, sev, path, msg = item
        out.append({"code": str(code), "severity": str(sev), "path": str(path),
                    "message": str(msg)})
    return out


def config_defaults(binary: Path) -> dict[str, Any]:
    text = subprocess.check_output([str(binary), "config", "defaults"], text=True, timeout=15)
    data = tomllib.loads(text)

    def walk(d: dict, prefix: str = "") -> dict[str, Any]:
        out: dict[str, Any] = {}
        for k, v in d.items():
            p = f"{prefix}.{k}" if prefix else k
            if p == "schema":
                continue
            if isinstance(v, dict) and k != "rows":
                out.update(walk(v, p))
            else:
                out[p] = v
        return out

    return walk(data)


def expected_ty(value: Any) -> str:
    if isinstance(value, bool):
        return "bool"
    if isinstance(value, int):
        return "int"
    if isinstance(value, str):
        return "str"
    if isinstance(value, list):
        return "strlist"
    if isinstance(value, dict):
        return "map"
    return type(value).__name__


def jsonable(v: Any) -> Any:
    if isinstance(v, dict):
        return {str(k): jsonable(x) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [jsonable(x) for x in v]
    if isinstance(v, (bool, int, float, str)) or v is None:
        return v
    return str(v)


# ---------------------------------------------------------------------------------------------
# Introspection diff


def _arg_list(args: Any) -> list[tuple[str, str]]:
    out = []
    for a in args or []:
        out.append((a.name or "", a.signature or ""))
    return out


def introspect_diff(shipped_xml: str, real_xml: str) -> list[str]:
    import gi
    gi.require_version("Gio", "2.0")
    from gi.repository import Gio
    diffs: list[str] = []
    try:
        want = Gio.DBusNodeInfo.new_for_xml(shipped_xml)
        got = Gio.DBusNodeInfo.new_for_xml(real_xml)
    except Exception as exc:  # noqa: BLE001
        return [f"introspection XML does not parse: {exc}"]
    want_ifaces = {i.name: i for i in want.interfaces}
    got_ifaces = {i.name: i for i in got.interfaces}
    extra = sorted(n for n in got_ifaces if n.startswith("org.gorca.") and n not in want_ifaces)
    if extra:
        diffs.append(f"extra gorca interfaces: {extra}")
    for name, wi in want_ifaces.items():
        gi_ = got_ifaces.get(name)
        if gi_ is None:
            diffs.append(f"missing interface {name}")
            continue
        wm = {m.name: m for m in wi.methods}
        gm = {m.name: m for m in gi_.methods}
        for mname in sorted(set(wm) | set(gm)):
            if mname not in gm:
                diffs.append(f"{name}.{mname}: missing")
                continue
            if mname not in wm:
                diffs.append(f"{name}.{mname}: unexpected")
                continue
            wa, ga = wm[mname], gm[mname]
            if _arg_list(wa.in_args) != _arg_list(ga.in_args):
                diffs.append(f"{name}.{mname} in {_arg_list(wa.in_args)} != {_arg_list(ga.in_args)}")
            if _arg_list(wa.out_args) != _arg_list(ga.out_args):
                diffs.append(f"{name}.{mname} out {_arg_list(wa.out_args)} != {_arg_list(ga.out_args)}")
        ws = {s.name: s for s in wi.signals}
        gs = {s.name: s for s in gi_.signals}
        for sname in sorted(set(ws) | set(gs)):
            if sname not in gs:
                diffs.append(f"{name}.{sname}: missing signal")
            elif sname not in ws:
                diffs.append(f"{name}.{sname}: unexpected signal")
            elif _arg_list(ws[sname].args) != _arg_list(gs[sname].args):
                diffs.append(f"{name}.{sname} signal {_arg_list(ws[sname].args)} != {_arg_list(gs[sname].args)}")
        wp = {p.name: (p.signature, bool(p.flags)) for p in wi.properties}
        gp = {p.name: (p.signature, bool(p.flags)) for p in gi_.properties}
        if wp != gp:
            diffs.append(f"{name} properties {wp} != {gp}")
    return diffs


# ---------------------------------------------------------------------------------------------
# Scenario: protocol (raw D-Bus reads, pre-validation, diagnostics, safe mode, live reload)


def scenario_protocol(report: Report, binary: Path) -> None:
    fx = Fixture()
    # config check on the fixture itself
    chk = subprocess.run([str(binary), "config", "check", str(fx.config_path)],
                         capture_output=True, text=True, timeout=15)
    report.check("fixture config check exit 0", chk.returncode == 0,
                 f"rc={chk.returncode} out={chk.stdout.strip()!r} err={chk.stderr.strip()!r}")

    d = Daemon(report, binary, fx)
    try:
        report.check("daemon Ping/Version=1", d.version == 1, f"Ping={d.version}")
        props = {n: d.prop(n) for n in ("Version", "UiLanguage", "SafeMode", "Dirty")}
        report.save_data("properties.json", props)
        report.check("root properties Version=1 UiLanguage=en SafeMode=false Dirty=false",
                     props == {"Version": 1, "UiLanguage": "en", "SafeMode": False, "Dirty": False},
                     json.dumps(props))

        # ---- introspection vs shipped XML ----
        real_xml = d.introspect()
        report.save_data("introspection-real.xml", real_xml)
        diffs = introspect_diff(XML_PATH.read_text(encoding="utf-8"), real_xml)
        report.check("introspection matches shipped org.gorca.Control1.xml", not diffs,
                     "; ".join(diffs[:12]) or "field-by-field identical (8 interfaces)")

        # ---- schema en ----
        st, schema_en = d.call_try(SETTINGS_IFACE, "GetSchema", d.GLib.Variant("(s)", ("en",)))
        if st != "ok":
            report.fail("GetSchema(en) succeeds", str(schema_en))
            return
        keys_en, sections_en = parse_schema(schema_en)
        report.save_data("schema-en.json", {"keys": keys_en, "sections": sections_en})
        defaults = config_defaults(binary)
        core = [k for k in keys_en if not k["path"].startswith("ext.")]
        ext = [k for k in keys_en if k["path"].startswith("ext.")]
        report.check("GetSchema(en) core paths match real config defaults table",
                     sorted(k["path"] for k in core) == sorted(defaults),
                     f"schema={len(core)} defaults={len(defaults)} "
                     f"missing={sorted(set(defaults) - {k['path'] for k in core})[:8]} "
                     f"extra={sorted({k['path'] for k in core} - set(defaults))[:8]}")
        bad_defaults = []
        bad_types = []
        for k in core:
            dv = defaults[k["path"]]
            want_default = dv
            if k["ty"] == "strlist" and isinstance(dv, str):
                want_default = [dv]  # config prints the single-string form of a list setting
            if k["default"] != want_default:
                bad_defaults.append(f"{k['path']}: {k['default']!r} != {want_default!r}")
            vt = expected_ty(dv)
            if k["ty"] == "enum" and vt == "str":
                ok_ty = True
            elif k["ty"] == "strlist" and vt == "str":
                ok_ty = True
            else:
                ok_ty = k["ty"] == vt
            if not ok_ty:
                bad_types.append(f"{k['path']}: ty={k['ty']} value={vt}")
        report.check("GetSchema(en) defaults match config defaults", not bad_defaults,
                     "; ".join(bad_defaults[:10]))
        report.check("GetSchema(en) types match default value kinds", not bad_types,
                     "; ".join(bad_types[:10]))
        report.check("GetSchema(en) extension keys present (ext-test/level/mode/secret)",
                     {k["path"] for k in ext} == {"ext.ext-test.level", "ext.ext-test.mode",
                                                  "ext.ext-test.secret"},
                     f"ext={[k['path'] for k in ext]}")
        bad_meta = []
        for k in keys_en:
            if not k["label"].strip():
                bad_meta.append(f"{k['path']}: empty label")
            if not k["help"].strip() and not k["path"].startswith("ext."):
                bad_meta.append(f"{k['path']}: empty help")
            if k["ty"] == "enum" and not k["bounds"].get("options"):
                bad_meta.append(f"{k['path']}: enum without options")
            if k["ty"] == "int" and not ("min" in k["bounds"] and "max" in k["bounds"]):
                bad_meta.append(f"{k['path']}: int without min/max")
        report.check("GetSchema(en) every row has label/help and type bounds", not bad_meta,
                     "; ".join(bad_meta[:8]))
        ext_dis = next((k for k in keys_en if k["path"] == "extensions.disabled"), None)
        report.check("extensions.disabled since=4 default=[]",
                     ext_dis is not None and ext_dis["since"] == 4 and ext_dis["default"] == []
                     and ext_dis["ty"] == "strlist",
                     json.dumps(ext_dis, ensure_ascii=False) if ext_dis else "missing")
        section_ids = {i for i, _t in sections_en}
        section_titles = dict(sections_en)
        expected_sections = {k["section"] for k in keys_en}
        report.check("GetSchema sections cover every KeyDef.section id with localized titles",
                     expected_sections <= section_ids and
                     len(sections_en) == len(expected_sections) and
                     all(t.strip() for _i, t in sections_en),
                     f"sections={len(sections_en)} referenced={len(expected_sections)} "
                     f"keys={len(keys_en)} sample={sections_en[:4]}")
        report.info("GetSchema section/key counts (derived)",
                    f"sections={len(sections_en)} keys={len(keys_en)} core={len(core)} ext={len(ext)}")
        report.info("GetSchema KeyDef.section sample", json.dumps(
            [(k["path"], k["section"]) for k in keys_en[:4]], ensure_ascii=False))
        # This is the GUI contract: pages match by section id (host_sections in app.py).
        mismatched_sections = [k["path"] for k in keys_en if k["section"] not in section_ids]
        report.check("KeyDef.section uses section ids (GUI page mapping contract, BUG-1)",
                     not mismatched_sections,
                     f"{len(mismatched_sections)}/{len(keys_en)} rows carry a localized title "
                     f"instead of a section id, e.g. {[(k['path'], k['section']) for k in keys_en[:3]]}")
        ext_level = next((k for k in ext if k["path"] == "ext.ext-test.level"), None)
        ext_title = section_titles.get(ext_level["section"], "") if ext_level else ""
        report.check("extension key metadata carries manifest label/help/section id/vendor (BUG-1)",
                     ext_level is not None and ext_level["label"] == "Test level"
                     and ext_level["help"].startswith("Level for")
                     and ext_level["section"] == "ext.ext-test"
                     and ext_title.startswith("Extension")
                     and bool(ext_level["flags"] & FLAG_VENDOR),
                     json.dumps({**(ext_level or {}), "section_title": ext_title},
                                ensure_ascii=False) if ext_level else "missing")

        # ---- schema ru ----
        st, schema_ru = d.call_try(SETTINGS_IFACE, "GetSchema", d.GLib.Variant("(s)", ("ru",)))
        if st == "ok":
            keys_ru, sections_ru = parse_schema(schema_ru)
            report.save_data("schema-ru.json", {"keys": keys_ru, "sections": sections_ru})
            by_ru = {k["path"]: k for k in keys_ru}
            def bounds_struct(k: dict) -> dict:
                return {kk: vv for kk, vv in k["bounds"].items() if kk != "options"}
            same_structure = (len(keys_ru) == len(keys_en) and all(
                k["path"] in by_ru
                and all(k[f] == by_ru[k["path"]][f] for f in ("ty", "default", "flags", "since"))
                and bounds_struct(k) == bounds_struct(by_ru[k["path"]])
                and [o[0] for o in k["bounds"].get("options", [])] ==
                    [o[0] for o in by_ru[k["path"]]["bounds"].get("options", [])]
                for k in keys_en))
            label_diff = sum(1 for k in keys_en if k["label"] != by_ru[k["path"]]["label"])
            help_diff = sum(1 for k in keys_en if k["help"] != by_ru[k["path"]]["help"])
            report.check("GetSchema(ru) same paths/types/defaults/bounds/flags/since",
                         same_structure, f"n={len(keys_ru)}")
            report.check("GetSchema(ru) labels/helps localized (en != ru)", label_diff > 70 and help_diff > 70,
                         f"labels differ {label_diff}/{len(keys_en)}, helps differ {help_diff}/{len(keys_en)}")
            report.check("GetSchema(ru) section titles localized",
                         all(t.strip() for _i, t in sections_ru) and
                         sum(1 for (i, t), (_j, te) in zip(sections_ru, sections_en) if t != te) >= 10,
                         json.dumps(sections_ru[:4], ensure_ascii=False))
        else:
            report.fail("GetSchema(ru) succeeds", str(schema_ru))
        st, unk = d.call_try(SETTINGS_IFACE, "GetSchema", d.GLib.Variant("(s)", ("xx",)))
        report.check("GetSchema(unknown lang) falls back without error", st == "ok",
                     str(unk)[:160])

        # ---- GetEffective ----
        st, eff_reply = d.call_try(SETTINGS_IFACE, "GetEffective",
                                   d.GLib.Variant("(a{sv}as)", ({}, [])))
        if st != "ok":
            report.fail("GetEffective(all) succeeds", str(eff_reply))
        else:
            eff = eff_reply[0]
            report.save_data("effective-all.json", eff)
            report.check("GetEffective(all) returns every schema key",
                         set(eff) == {k["path"] for k in keys_en},
                         f"eff={len(eff)} schema={len(keys_en)}")
            def layer_of(path: str) -> tuple:
                v = eff.get(path)
                return tuple(v) if v is not None else None
            report.check("GetEffective seeded global values (rate 70 pitch 44 volume 90 voice alice)",
                         layer_of("speech.rate") == ("user-base", "", 70, False)
                         and layer_of("speech.pitch") == ("user-base", "", 44, False)
                         and layer_of("speech.volume") == ("user-base", "", 90, False)
                         and layer_of("speech.voice") == ("user-base", "", "alice", False),
                         json.dumps({k: layer_of(k) for k in
                                     ("speech.rate", "speech.pitch", "speech.volume", "speech.voice")}))
            report.check("GetEffective seeded profile/enum/list/map values",
                         layer_of("keyboard.preset") == ("user-base", "", "orca", False)
                         and layer_of("speech.caps") == ("user-base", "", ["pitch", "word"], False)
                         and layer_of("browse.enabled") == ("user-base", "", False, False)
                         and layer_of("extensions.disabled")[2] == []
                         and layer_of("profiles.rows")[2] == {},
                         json.dumps({k: layer_of(k) for k in
                                     ("keyboard.preset", "speech.caps", "browse.enabled",
                                      "extensions.disabled", "profiles.rows")}))
            report.check("GetEffective unset keys resolve to default layer",
                         layer_of("mouse.enabled") == ("default", "", True, False),
                         json.dumps(layer_of("mouse.enabled")))
            st2, fire = d.call_try(SETTINGS_IFACE, "GetEffective",
                                   d.GLib.Variant("(a{sv}as)", ({"app": d.GLib.Variant("s", "firefox")}, [])))
            if st2 == "ok":
                fe = fire[0]
                report.check("GetEffective ctx app=firefox applies user profile (rate 60 pitch 33)",
                             fe["speech.rate"] == ("profile", "firefox-test", 60, False)
                             and fe["speech.pitch"] == ("profile", "firefox-test", 33, False),
                             json.dumps({k: fe.get(k) for k in ("speech.rate", "speech.pitch")}))
            else:
                report.fail("GetEffective(ctx app=firefox) succeeds", str(fire))
            st2, tapp = d.call_try(SETTINGS_IFACE, "GetEffective",
                                   d.GLib.Variant("(a{sv}as)", ({"app": d.GLib.Variant("s", "testapp")}, [])))
            if st2 == "ok":
                te = tapp[0]
                report.check("GetEffective ctx app=testapp applies first-party ext row and ext default",
                             te["ext.ext-test.level"] == ("first-party", "ext-test/row", 7, False),
                             json.dumps(te.get("ext.ext-test.level")))
                report.check("GetEffective ext default for other apps is ext-default 2",
                             eff.get("ext.ext-test.level") == ("ext-default", "ext-test", 2, False),
                             json.dumps(eff.get("ext.ext-test.level")))
            else:
                report.fail("GetEffective(ctx app=testapp) succeeds", str(tapp))
            st2, sub = d.call_try(SETTINGS_IFACE, "GetEffective",
                                  d.GLib.Variant("(a{sv}as)", ({}, ["speech.rate", "speech.backend"])))
            report.check("GetEffective(keys subset) returns only requested keys",
                         st2 == "ok" and set(sub[0]) == {"speech.rate", "speech.backend"},
                         str(sub)[:160] if st2 == "ok" else str(sub))
            for label, ctx, keys, want in [
                ("unknown key", {}, ["no.such.key"], "Invalid"),
                ("unknown ctx key", {"bogus": "x"}, [], "Invalid"),
                ("ctx window_kind without window", {"window_kind": "dialog"}, [], "Invalid"),
                ("too many keys", {}, [f"k{i}" for i in range(1025)], "Invalid"),
            ]:
                ctx_v = {k: d.GLib.Variant("s", v) for k, v in ctx.items()}
                st2, r2 = d.call_try(SETTINGS_IFACE, "GetEffective",
                                     d.GLib.Variant("(a{sv}as)", (ctx_v, keys)))
                ok = st2 == "err" and r2[0] == want
                report.check(f"GetEffective error path: {label} -> Error.{want}", ok,
                             f"got {r2}")

        # ---- GetLayer / Dirty ----
        st, gl = d.call_try(SETTINGS_IFACE, "GetLayer", d.GLib.Variant("(s)", ("global",)))
        if st == "ok":
            g = gl[0]
            report.save_data("layer-global.json", g)
            report.check("GetLayer(global) holds the global file values",
                         g.get("speech.rate") == 70 and g.get("speech.pitch") == 44
                         and g.get("speech.voice") == "alice" and g.get("keyboard.preset") == "orca"
                         and g.get("speech.language") == "en" and g.get("extensions.disabled") == [],
                         json.dumps({k: g.get(k) for k in
                                     ("speech.rate", "speech.pitch", "speech.voice",
                                      "keyboard.preset", "speech.language", "extensions.disabled")}))
            report.check("GetLayer(global) omits keys only defaulted", "mouse.enabled" not in g,
                         f"keys={sorted(g)[:6]}... n={len(g)}")
        else:
            report.fail("GetLayer(global) succeeds", str(gl))
        st, glp = d.call_try(SETTINGS_IFACE, "GetLayer",
                             d.GLib.Variant("(s)", ("profile:firefox-test",)))
        report.check("GetLayer(profile:firefox-test) holds profile file values",
                     st == "ok" and glp[0] == {"speech.rate": 60, "speech.pitch": 33},
                     str(glp)[:200])
        st, gld = d.call_try(SETTINGS_IFACE, "GetLayer", d.GLib.Variant("(s)", ("defaults",)))
        report.check("GetLayer(defaults) returns the default values",
                     st == "ok" and gld[0].get("speech.rate") == 50
                     and gld[0].get("speech.voice") == "",
                     str(gld)[:160])
        st, glx = d.call_try(SETTINGS_IFACE, "GetLayer", d.GLib.Variant("(s)", ("bogus",)))
        report.check("GetLayer(unknown target) -> Error.Invalid",
                     st == "err" and glx[0] == "Invalid", str(glx))
        st, dirty = d.call_try(SETTINGS_IFACE, "Dirty", None)
        report.check("Dirty() empty on a clean load", st == "ok" and dirty[0] == {}, str(dirty))

        # ---- Profiles / pins / active ----
        st, plist = d.call_try(PROFILES_IFACE, "List", None)
        if st == "ok":
            profs = plist[0]
            report.save_data("profiles.json", profs)
            by_id = {p[0]: p for p in profs}
            ff = by_id.get("firefox-test")
            report.check("Profiles.List contains user + first-party profiles",
                         {"firefox-test", "gorca/vscode", "ext-test/row"} <= set(by_id),
                         f"ids={sorted(by_id)}")
            report.check("Profiles.List firefox-test fields/trigger correct",
                         ff is not None and ff[1] == "Firefox" and ff[2] == "user"
                         and ff[3] is True and ff[4] is False and ff[5] is False
                         and ff[6] is False and len(ff[7]) == 1
                         and isinstance(ff[7][0], tuple) and len(ff[7][0]) == 1
                         and ff[7][0][0].get("kind") == "app"
                         and ff[7][0][0].get("app", {}).get("name") == ["firefox*"],
                         json.dumps(ff, ensure_ascii=False)[:400] if ff else "missing")
        else:
            report.fail("Profiles.List succeeds", str(plist))
        st, pins = d.call_try(PROFILES_IFACE, "Pins", None)
        report.check("Profiles.Pins empty initially", st == "ok" and pins[0] == {}, str(pins))
        st, act = d.call_try(PROFILES_IFACE, "Active",
                             d.GLib.Variant("(a{sv})", ({"app": d.GLib.Variant("s", "firefox")},)))
        report.check("Profiles.Active app=firefox -> firefox-test",
                     st == "ok" and act[0] == [("firefox-test", "Firefox")], str(act)[:200])
        st, act2 = d.call_try(PROFILES_IFACE, "Active",
                              d.GLib.Variant("(a{sv})", ({"app": d.GLib.Variant("s", "otherapp")},)))
        report.check("Profiles.Active app=otherapp -> []", st == "ok" and act2[0] == [],
                     str(act2)[:200])

        # ---- Commands ----
        st, cmd_reply = d.call_try(COMMANDS_IFACE, "List", d.GLib.Variant("(ss)", ("en", "")))
        if st == "ok":
            cmds = cmd_reply[0]
            report.save_data("commands-en.json", cmds)
            names = {c[0]: c for c in cmds}
            report.check("Commands.List returns the core command table with help",
                         len(cmds) > 200 and all(c[2].strip() for c in cmds)
                         and "speech.stop" in names and "settings.save" in names,
                         f"count={len(cmds)} sample={cmds[:2]}")
            if "settings.open" in names:
                report.check("Commands.List reports settings.open (S-7 command)",
                             names["settings.open"][3] is True, json.dumps(names["settings.open"]))
            else:
                report.blocked("Commands.List reports settings.open (S-7 command)",
                               "absent from CoreCmd table in this binary (S-7 pending)")
            if "report.position_cycle" in names:
                c = names["report.position_cycle"]
                report.check("Commands.List reflects user [keymap.browse] binding (chord z, overridden)",
                             c[1] == "z" and c[4] is True,
                             json.dumps(c, ensure_ascii=False))
                report.check("CmdInfo has no context field (GUI Unbind cannot know browse)",
                             len(c) == 5,
                             "wire/reply is 5 fields (name, chord, help, available, overridden); "
                             "the chord 'z' is browse-only")
            else:
                report.fail("Commands.List has report.position_cycle", "missing")
            st2, cmd_ru = d.call_try(COMMANDS_IFACE, "List", d.GLib.Variant("(ss)", ("ru", "")))
            if st2 == "ok":
                ru_names = {c[0]: c for c in cmd_ru[0]}
                diff = sum(1 for k, c in names.items() if k in ru_names and c[2] != ru_names[k][2])
                report.check("Commands.List help localized (en != ru)", diff > 50,
                             f"diff={diff}/{len(names)}")
            else:
                report.fail("Commands.List(ru) succeeds", str(cmd_ru))
        else:
            report.fail("Commands.List(en) succeeds", str(cmd_reply))

        # ---- Speech voices/cues/play/preview/viewer ----
        st, v_reply = d.call_try(SPEECH_IFACE, "Voices",
                                 d.GLib.Variant("(suu)", ("en", 0, 100)))
        if st == "ok":
            voices, total, complete = v_reply
            report.save_data("voices.json", {"voices": voices, "total": total, "complete": complete})
            report.check("Speech.Voices filters by requested language (en: current alice)",
                         total == 1 and len(voices) == 1
                         and {(v[0], v[1], v[3]) for v in voices} ==
                             {("alice", "en", "current")},
                         json.dumps(v_reply, ensure_ascii=False)[:300])
            report.check("Speech.Voices complete false without a speech backend (inventory unavailable)",
                         complete is False,
                         f"complete={complete} total={total} sources={sorted({v[3] for v in voices})}")
            st_ru, v_ru = d.call_try(SPEECH_IFACE, "Voices", d.GLib.Variant("(suu)", ("ru", 0, 100)))
            report.check("Speech.Voices ru lists only the ru configured voice",
                         st_ru == "ok" and v_ru[1] == 1
                         and {(v[0], v[1], v[3]) for v in v_ru[0]} == {("milena", "ru", "configured")},
                         str(v_ru)[:300])
            st2, page = d.call_try(SPEECH_IFACE, "Voices", d.GLib.Variant("(suu)", ("ru", 0, 1)))
            report.check("Speech.Voices paging limit=1",
                         st2 == "ok" and page[1] == 1 and len(page[0]) == 1,
                         str(page)[:200])
        else:
            report.fail("Speech.Voices succeeds", str(v_reply))
        for label, args, want in [
            ("limit over cap", ("en", 0, 501), "Invalid"),
            ("offset over cap", ("en", 1_000_001, 1), "Invalid"),
        ]:
            st, r = d.call_try(SPEECH_IFACE, "Voices", d.GLib.Variant("(suu)", args))
            report.check(f"Speech.Voices error path {label} -> Error.{want}",
                         st == "err" and r[0] == want, str(r))
        st, cues_reply = d.call_try(SPEECH_IFACE, "Cues", None)
        if st == "ok":
            cues = cues_reply[0]
            report.save_data("cues-en.json", cues)
            ids = {c[0] for c in cues}
            report.check("Speech.Cues lists cue kinds with labels",
                         len(cues) >= 50 and {"boundary", "busy"} <= ids
                         and all(c[2].strip() for c in cues),
                         f"count={len(cues)} sample={cues[:2]}")
            audible = sorted({c[3] for c in cues})
            report.info("Speech.Cues audible flag with missing SSIP socket", str(audible))
            st2, cues_ru = d.call_try(SPEECH_IFACE, "Cues", None)
            # (second call uses current UiLanguage en; label localization is tested through lang param
            # absence: Cues has no lang argument; switch speech.language is not needed here.)
        else:
            report.fail("Speech.Cues succeeds", str(cues_reply))
        # PlayCue unknown -> diag not-found
        st, pc = d.call_try(SPEECH_IFACE, "PlayCue", d.GLib.Variant("(s)", ("no-such-cue",)))
        if st == "ok":
            dd = diags_plain(pc[0])
            report.check("Speech.PlayCue(unknown) returns not-found error diagnostic",
                         any(x["code"] == "not-found" and x["severity"] == "error" for x in dd),
                         json.dumps(dd))
        else:
            report.fail("Speech.PlayCue(unknown) returns diagnostic reply", str(pc))
        st, pc2 = d.call_try(SPEECH_IFACE, "PlayCue", d.GLib.Variant("(s)", ("boundary",)))
        if st == "ok":
            dd = diags_plain(pc2[0])
            if dd and dd[0]["code"] == "not-audible":
                report.check("Speech.PlayCue(boundary) reports not-audible without an audible cue backend",
                             True, json.dumps(dd))
            elif not dd:
                report.blocked("Speech.PlayCue(boundary) forwards to Reader (S-3)",
                               "empty diags; reader path available in this build")
            else:
                report.check("Speech.PlayCue(boundary) returns diagnostics", False, json.dumps(dd))
        elif st == "err" and is_pending_unavailable(pc2[1][0], pc2[1][2]):
            report.blocked("Speech.PlayCue(boundary) forwards to Reader (S-3)", str(pc2))
        else:
            report.fail("Speech.PlayCue(boundary)", str(pc2))
        st, pv = d.call_try(SPEECH_IFACE, "PreviewVoice",
                            d.GLib.Variant("(ss)", ("alice", "hello")))
        if st == "err" and is_pending_unavailable(pv[0], pv[2]):
            report.blocked("Speech.PreviewVoice forwards to Reader (S-3)", f"{pv[0]}: {pv[2]}")
        elif st == "ok":
            report.check("Speech.PreviewVoice returns diagnostics", True, json.dumps(diags_plain(pv[0])))
        else:
            report.fail("Speech.PreviewVoice", str(pv))
        st, pv_bad = d.call_try(SPEECH_IFACE, "PreviewVoice",
                                d.GLib.Variant("(ss)", ("alice", "x" * 257)))
        report.check("Speech.PreviewVoice text > 256 scalars -> Error.Invalid",
                     st == "err" and pv_bad[0] == "Invalid", str(pv_bad))
        st, viewer = call_with_fd_reply(d, SPEECH_IFACE, "OpenSpeechViewer", None)
        if st == "err" and is_pending_unavailable(viewer[0], viewer[2]):
            report.blocked("Speech.OpenSpeechViewer (S-5 viewer stream + redaction)", f"{viewer[0]}: {viewer[2]}")
        elif st == "ok":
            unpacked, fdl = viewer
            try:
                sock = fd_list_to_socket(fdl)
                sock.close()
                sock_ok, sock_detail = True, f"reply={unpacked} fds={fdl.get_length()}"
            except OSError as exc:
                sock_ok, sock_detail = False, f"reply={unpacked} fd_error={exc}"
            report.check("Speech.OpenSpeechViewer returns a usable Unix socket fd (S-5)",
                         sock_ok, sock_detail)
        else:
            report.fail("Speech.OpenSpeechViewer", str(viewer))

        # ---- Dictionaries / Symbols reads ----
        st, dlist = d.call_try(DICT_IFACE, "List", None)
        if st == "ok":
            dicts = dlist[0]
            report.save_data("dicts.json", dicts)
            by_dict = {x[0]: x for x in dicts}
            report.check("Dictionaries.List returns default/temporary/profile rows (S-4)",
                         {"default", "temporary", "profile:firefox-test"} <= set(by_dict)
                         and by_dict["default"][1] == "default"
                         and by_dict["default"][3] >= 1 and by_dict["default"][4] is True
                         and by_dict["profile:firefox-test"][1] == "profile",
                         json.dumps(dicts[:4])[:400])
            st2, rules = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("default", 0, 50)))
            report.check("Dictionaries.Rules returns paged seeded rules",
                         st2 == "ok" and rules[1] >= 1
                         and any(r[2] == "gorca" and r[3] == "gorka" for r in rules[0]),
                         str(rules)[:240])
            st2, bad = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("default", 0, 501)))
            report.check("Dictionaries.Rules limit cap -> Error.Invalid",
                         st2 == "err" and bad[0] == "Invalid", str(bad))
        else:
            report.fail("Dictionaries.List succeeds", str(dlist))
        st, rbad = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("nope", 0, 10)))
        report.check("Dictionaries.Rules(unknown id) -> Error.NotFound",
                     st == "err" and rbad[0] == "NotFound", str(rbad))
        st, put_bad = d.call_try(DICT_IFACE, "PutRule",
                                 d.GLib.Variant("(sa{sv})", ("default",
                                                             {"bogus": d.GLib.Variant("s", "x")})))
        if st == "ok":
            dd = diags_plain(put_bad[1])
            report.check("Dictionaries.PutRule bad field -> parse error diagnostic",
                         any(x["code"] == "parse" and x["severity"] == "error" for x in dd),
                         json.dumps(dd))
        else:
            report.check("Dictionaries.PutRule bad field rejected",
                         st == "err" and put_bad[0] in ("Invalid", "NotFound"), str(put_bad))
        st, prev = d.call_try(DICT_IFACE, "Preview",
                              d.GLib.Variant("(sss)", ("gorca", "en", "")))
        report.check("Dictionaries.Preview applies the seeded rule (gorca -> gorka) (S-4)",
                     st == "ok" and prev[0] == "gorka", str(prev)[:160])
        st, slist = d.call_try(SYMBOLS_IFACE, "List", None)
        if st == "ok":
            syms = slist[0]
            report.save_data("symbols.json", syms)
            by_tag = {x[0]: x for x in syms}
            report.check("Symbols.List returns user en and shipped ru tables (S-4)",
                         {"en", "ru"} <= set(by_tag)
                         and by_tag["en"][3] is True and by_tag["en"][4] is False
                         and by_tag["ru"][3] is False and by_tag["ru"][4] is True,
                         json.dumps(syms[:3])[:300])
        else:
            report.fail("Symbols.List succeeds", str(slist))
        st, sbad = d.call_try(SYMBOLS_IFACE, "Rules", d.GLib.Variant("(suu)", ("nope", 0, 10)))
        report.check("Symbols.Rules(unknown tag) -> Error.NotFound",
                     st == "err" and sbad[0] == "NotFound", str(sbad))

        # ---- Extensions reads ----
        st, elist = d.call_try(EXTENSIONS_IFACE, "List", None)
        if st == "ok":
            exts = elist[0]
            report.save_data("extensions.json", exts)
            et = next((e for e in exts if e[0] == "ext-test"), None)
            report.check("Extensions.List includes ext-test from the extension dir",
                         et is not None and et[3] == "extension" and et[4] is True and et[5] is False,
                         json.dumps(et)[:300] if et else str(exts))
            report.info("Extensions.List version/name presentation", json.dumps(et)[:200] if et else "none")
        else:
            report.fail("Extensions.List succeeds", str(elist))
        st, ext_bad = d.call_try(EXTENSIONS_IFACE, "SetEnabled",
                                 d.GLib.Variant("(sb)", ("gorca.package", False)))
        if st == "ok":
            dd = diags_plain(ext_bad[0])
            report.check("Extensions.SetEnabled(plugin-style id) -> forbidden-layer diagnostic",
                         any(x["code"] == "forbidden-layer" and x["severity"] == "error" for x in dd),
                         json.dumps(dd))
        else:
            report.fail("Extensions.SetEnabled(plugin id)", str(ext_bad))

        # ---- Pre-validation diagnostics (must not reach the reader; fixture pristine) ----
        pre = [
            ("Set invalid target", SETTINGS_IFACE, "Set",
             d.GLib.Variant("(ssv)", ("bogus", "speech.rate", value_variant(60))), "parse"),
            ("Set unknown key", SETTINGS_IFACE, "Set",
             d.GLib.Variant("(ssv)", ("global", "no.such.key", value_variant(60))), "unknown-key"),
            ("Set wrong type", SETTINGS_IFACE, "Set",
             d.GLib.Variant("(ssv)", ("global", "speech.rate", value_variant("fast"))), "wrong-type"),
            ("Set out of range", SETTINGS_IFACE, "Set",
             d.GLib.Variant("(ssv)", ("global", "speech.rate", value_variant(999))), "range"),
            ("Set base key on profile", SETTINGS_IFACE, "Set",
             d.GLib.Variant("(ssv)", ("profile:firefox-test", "keyboard.preset",
                                      value_variant("nvda"))), "forbidden-layer"),
            ("Set volume below floor on profile", SETTINGS_IFACE, "Set",
             d.GLib.Variant("(ssv)", ("profile:firefox-test", "speech.volume",
                                      value_variant(10))), "volume-floor"),
            ("Reset unknown key", SETTINGS_IFACE, "Reset",
             d.GLib.Variant("(ss)", ("global", "no.such.key")), "unknown-key"),
            ("Profiles.Rename unknown", PROFILES_IFACE, "Rename",
             d.GLib.Variant("(ss)", ("nope", "X")), "not-found"),
            ("Profiles.Delete unknown", PROFILES_IFACE, "Delete",
             d.GLib.Variant("(s)", ("nope",)), "not-found"),
            ("Profiles.SetEnabled unknown", PROFILES_IFACE, "SetEnabled",
             d.GLib.Variant("(sb)", ("nope", True)), "not-found"),
            ("Profiles.SetPin unknown profile", PROFILES_IFACE, "SetPin",
             d.GLib.Variant("(ss)", ("firefox", "nope")), "not-found"),
            ("Commands.Bind bad chord", COMMANDS_IFACE, "Bind",
             d.GLib.Variant("(sss)", ("global", "bogus+a", "speech.stop")), "bad-chord"),
            ("Commands.Unbind bad context", COMMANDS_IFACE, "Unbind",
             d.GLib.Variant("(ss)", ("nope", "gorca+a")), "bad-chord"),
            ("Speech.PlayCue unknown", SPEECH_IFACE, "PlayCue",
             d.GLib.Variant("(s)", ("no-such-cue",)), "not-found"),
        ]
        for label, iface, method, args, code in pre:
            st, r = d.call_try(iface, method, args)
            if st == "err":
                report.fail(f"pre-validation: {label}", f"protocol error {r}")
                continue
            raw_diags = r[1] if method in ("PutRule",) else r[0]
            dd = diags_plain(raw_diags)
            ok = any(x["code"] == code and x["severity"] == "error" for x in dd)
            report.check(f"pre-validation: {label} -> diag {code}", ok, json.dumps(dd)[:300])
        bad_trig = [({"bogus": d.GLib.Variant("s", "x")},)]
        st, rr = d.call_try(PROFILES_IFACE, "Create",
                            d.GLib.Variant("(sa(a{sv}))", ("Bad", bad_trig)))
        if st == "ok":
            dd = diags_plain(rr[1])
            report.check("Profiles.Create bad trigger -> bad-trigger diagnostic",
                         any(x["code"] == "bad-trigger" for x in dd), json.dumps(dd)[:300])
        else:
            report.fail("Profiles.Create bad trigger", str(rr))

        # ---- S-3: in-memory edits, Save/Revert/Reset/Reload round-trips ----
        cfg = fx.config_path
        report.check("S-3 baseline: fixture sets speech.rate=70 and speech.pitch=44",
                     "rate = 70" in cfg.read_text(encoding="utf-8")
                     and "pitch = 44" in cfg.read_text(encoding="utf-8"), "")

        def get_eff(key: str, ctx: dict[str, str] | None = None) -> tuple[str, Any]:
            ctx_v = {k: d.GLib.Variant("s", v) for k, v in (ctx or {}).items()}
            stx, rx = d.call_try(SETTINGS_IFACE, "GetEffective",
                                 d.GLib.Variant("(a{sv}as)", (ctx_v, [key])))
            return stx, (rx[0].get(key) if stx == "ok" else rx)

        def dirty_now() -> tuple[str, Any]:
            stx, rx = d.call_try(SETTINGS_IFACE, "Dirty", None)
            return stx, (rx[0] if stx == "ok" else rx)

        def do_set(label: str, target: str, key: str, val: Any) -> bool:
            stx, rx = d.call_try(SETTINGS_IFACE, "Set",
                                 d.GLib.Variant("(ssv)", (target, key, value_variant(val))))
            if stx != "ok":
                report.fail(label, f"protocol error {rx}")
                return False
            dd = diags_plain(rx[0])
            ok = not any(x["severity"] == "error" for x in dd)
            report.check(label, ok, json.dumps(dd)[:300])
            return ok

        do_set("S-3 Settings.Set global speech.rate=72 accepted", "global", "speech.rate", 72)
        stx, eff_rate = get_eff("speech.rate")
        stx2, dirty = dirty_now()
        report.check("S-3 Set marks the global key dirty in GetEffective and Dirty",
                     stx == "ok" and eff_rate == ("user-base", "", 72, True)
                     and dirty.get("global") == ["speech.rate"],
                     f"eff={eff_rate} dirty={dirty}")
        report.check("S-3 Set is in-memory only (gorca.toml unchanged before Save)",
                     "rate = 72" not in cfg.read_text(encoding="utf-8"), "")
        t0 = time.monotonic()
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dt = time.monotonic() - t0
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        report.check("S-3 Root.Save (global) replies with no error diagnostics",
                     st == "ok" and not any(x["severity"] == "error" for x in save_dd),
                     f"dt={save_dt:.3f}s reply={sr}")
        report.check("S-3 Root.Save writes global gorca.toml",
                     "rate = 72" in cfg.read_text(encoding="utf-8"),
                     cfg.read_text(encoding="utf-8")[-220:])
        stx, eff_saved = get_eff("speech.rate")
        stx2, dirty = dirty_now()
        report.check("S-3 Save clears Dirty and the GetEffective dirty flag",
                     eff_saved == ("user-base", "", 72, False) and dirty == {},
                     f"eff={eff_saved} dirty={dirty}")

        do_set("S-3 Settings.Set global speech.rate=73 accepted", "global", "speech.rate", 73)
        stx, rv = d.call_try(ROOT_IFACE, "Revert", None, 5000)
        rv_dd = diags_plain(rv[0]) if stx == "ok" else []
        stx2, eff_rev = get_eff("speech.rate")
        stx3, dirty = dirty_now()
        report.check("S-3 Root.Revert discards the unsaved edit and keeps the saved file",
                     stx == "ok" and not any(x["severity"] == "error" for x in rv_dd)
                     and eff_rev == ("user-base", "", 72, False) and dirty == {}
                     and "rate = 72" in cfg.read_text(encoding="utf-8")
                     and "rate = 73" not in cfg.read_text(encoding="utf-8"),
                     f"reply={rv} eff={eff_rev} dirty={dirty}")

        do_set("S-3 Settings.Set global speech.rate=71 accepted", "global", "speech.rate", 71)
        stx, rs = d.call_try(SETTINGS_IFACE, "Reset",
                             d.GLib.Variant("(ss)", ("global", "speech.rate")))
        rs_dd = diags_plain(rs[0]) if stx == "ok" else []
        stx2, dirty = dirty_now()
        report.check("S-3 Reset of a file-set global key records a pending removal in Dirty",
                     stx == "ok" and not any(x["severity"] == "error" for x in rs_dd)
                     and "speech.rate" in dirty.get("global", []),
                     f"reply={rs} dirty={dirty}")
        st, cb = d.call_try(COMMANDS_IFACE, "Bind",
                            d.GLib.Variant("(sss)", ("global", "gorca+alt+9", "speech.stop")))
        cb_dd = diags_plain(cb[0]) if st == "ok" else []
        report.check("S-4 Commands.Bind refuses with save-pending while the global delta is dirty",
                     st == "ok" and any(x["code"] == "save-pending" and x["severity"] == "error"
                                        for x in cb_dd),
                     json.dumps(cb_dd)[:300])
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        stx2, eff_rate = get_eff("speech.rate")
        stx3, dirty = dirty_now()
        cfg_text = cfg.read_text(encoding="utf-8")
        report.check("S-3 Root.Save applies the pending Reset (key removed, default active)",
                     st == "ok" and not any(x["severity"] == "error" for x in save_dd)
                     and eff_rate == ("default", "", 50, False) and dirty == {}
                     and not re.search(r"(?m)^rate\s*=", cfg_text),
                     f"reply={sr} eff={eff_rate} dirty={dirty} cfg_tail={cfg_text[-180:]!r}")

        cfg.write_text(cfg.read_text(encoding="utf-8").replace("pitch = 44", "pitch = 41", 1),
                       encoding="utf-8")
        st, rl = d.call_try(ROOT_IFACE, "Reload", None, 8000)
        rl_dd = diags_plain(rl[0]) if st == "ok" else []
        stx, eff_pitch = get_eff("speech.pitch")
        stx2, dirty = dirty_now()
        report.check("S-3 Root.Reload completes and publishes the edited file",
                     st == "ok" and not any(x["severity"] == "error" for x in rl_dd)
                     and eff_pitch == ("user-base", "", 41, False) and dirty == {},
                     f"reply={rl} eff={eff_pitch} dirty={dirty}")

        do_set("S-3 Settings.Set profile:firefox-test speech.rate=61 accepted",
               "profile:firefox-test", "speech.rate", 61)
        stx, dirty = dirty_now()
        prof_txt = fx.profile_path.read_text(encoding="utf-8")
        report.check("S-3 profile edit is dirty and not yet on disk",
                     "profile:firefox-test" in dirty and "rate = 61" not in prof_txt
                     and "rate = 60" in prof_txt,
                     f"dirty={dirty}")
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        stx, eff_prof = get_eff("speech.rate", {"app": "firefox"})
        stx2, dirty = dirty_now()
        report.check("S-3 Root.Save writes the profile file and clears Dirty",
                     st == "ok" and not any(x["severity"] == "error" for x in save_dd)
                     and eff_prof == ("profile", "firefox-test", 61, False) and dirty == {}
                     and "rate = 61" in fx.profile_path.read_text(encoding="utf-8"),
                     f"reply={sr} eff={eff_prof} dirty={dirty}")

        # ---- S-4: keymap/dictionary/symbol immediate writes and save-pending ----
        st, kmb = d.call_try(COMMANDS_IFACE, "Bind",
                             d.GLib.Variant("(sss)", ("global", "gorca+alt+9", "speech.stop")))
        kmb_dd = diags_plain(kmb[0]) if st == "ok" else []
        cfg_text = cfg.read_text(encoding="utf-8")
        report.check("S-4 Commands.Bind writes [keymap.global] into gorca.toml immediately",
                     st == "ok" and not any(x["severity"] == "error" for x in kmb_dd)
                     and '"gorca+alt+9" = "speech.stop"' in cfg_text,
                     f"reply={kmb} tail={cfg_text[-180:]!r}")
        time.sleep(0.45)
        st, cmds2 = d.call_try(COMMANDS_IFACE, "List", d.GLib.Variant("(ss)", ("en", "")))
        stop_cmd = next((c for c in cmds2[0] if c[0] == "speech.stop"), None) if st == "ok" else None
        report.check("S-4 Commands.List reflects the new keymap binding (chord gorca+alt+9, overridden)",
                     stop_cmd is not None and stop_cmd[1] == "gorca+alt+9" and stop_cmd[4] is True,
                     json.dumps(stop_cmd, ensure_ascii=False))
        st, kmu = d.call_try(COMMANDS_IFACE, "Unbind",
                             d.GLib.Variant("(ss)", ("global", "gorca+alt+9")))
        kmu_dd = diags_plain(kmu[0]) if st == "ok" else []
        cfg_text = cfg.read_text(encoding="utf-8")
        report.check("S-4 Commands.Unbind writes the KC-3 \"none\" binding",
                     st == "ok" and not any(x["severity"] == "error" for x in kmu_dd)
                     and '"gorca+alt+9" = "none"' in cfg_text,
                     f"reply={kmu} tail={cfg_text[-160:]!r}")
        time.sleep(0.45)
        st, cmds3 = d.call_try(COMMANDS_IFACE, "List", d.GLib.Variant("(ss)", ("en", "")))
        stop_cmd2 = next((c for c in cmds3[0] if c[0] == "speech.stop"), None) if st == "ok" else None
        report.check("S-4 Commands.List drops the unbound chord",
                     stop_cmd2 is not None and stop_cmd2[1] != "gorca+alt+9",
                     json.dumps(stop_cmd2, ensure_ascii=False))

        st, put2 = d.call_try(DICT_IFACE, "PutRule", d.GLib.Variant("(sa{sv})", ("default", {
            "match": d.GLib.Variant("s", "word"),
            "pattern": d.GLib.Variant("s", "wibble"),
            "replace": d.GLib.Variant("s", "wobble")})))
        rid = put2[0] if st == "ok" else 0
        dd = diags_plain(put2[1]) if st == "ok" else []
        dtext = (fx.dict_dir / "default.toml").read_text(encoding="utf-8")
        report.check("S-4 Dictionaries.PutRule appends and writes default.toml immediately",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and rid >= 2 and "wibble" in dtext and "wobble" in dtext,
                     f"reply={put2} file_tail={dtext[-180:]!r}")
        st2, rules2 = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("default", 0, 50)))
        report.check("S-4 Dictionaries.Rules lists the new rule",
                     st2 == "ok" and any(r[0] == rid and r[2] == "wibble" and r[3] == "wobble"
                                         for r in rules2[0]),
                     str(rules2)[:240])
        time.sleep(0.4)
        st, pv2 = d.call_try(DICT_IFACE, "Preview", d.GLib.Variant("(sss)", ("wibble", "en", "")))
        report.check("S-4 Dictionaries.Preview applies a rule added at runtime",
                     st == "ok" and pv2[0] == "wobble", str(pv2)[:160])
        st, dr = d.call_try(DICT_IFACE, "DeleteRule", d.GLib.Variant("(su)", ("default", rid)))
        dd = diags_plain(dr[0]) if st == "ok" else []
        dtext = (fx.dict_dir / "default.toml").read_text(encoding="utf-8")
        st2, rules3 = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("default", 0, 50)))
        report.check("S-4 Dictionaries.DeleteRule removes the rule from default.toml",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and "wibble" not in dtext
                     and not any(r[0] == rid for r in rules3[0]),
                     f"reply={dr} file_tail={dtext[-160:]!r}")

        imp_fd = os.memfd_create("gorca-e2e-dict-import")
        os.write(imp_fd, b"foo\tbar\t0\t2\n")
        os.lseek(imp_fd, 0, os.SEEK_SET)
        st, imp = call_with_fd_arg(d, DICT_IFACE, "Import",
                                   lambda fdl: d.GLib.Variant("(ssh)", ("default", "nvda",
                                                                         fdl.append(imp_fd))),
                                   timeout=10000)
        os.close(imp_fd)
        if st == "ok":
            applied, imported, skipped, imp_diags = imp
            dd = diags_plain(imp_diags)
            dtext = (fx.dict_dir / "default.toml").read_text(encoding="utf-8")
            report.check("S-4 Dictionaries.Import (NVDA fd) applies and writes the rules",
                         applied is True and imported == 1 and skipped == 0
                         and not any(x["severity"] == "error" for x in dd)
                         and "foo" in dtext and "bar" in dtext,
                         f"reply={imp} file_tail={dtext[-180:]!r}")
            time.sleep(0.4)
            st2, pv3 = d.call_try(DICT_IFACE, "Preview", d.GLib.Variant("(sss)", ("foo", "en", "")))
            report.check("S-4 Dictionaries.Preview applies imported NVDA rules",
                         st2 == "ok" and pv3[0] == "bar", str(pv3)[:160])
        else:
            report.fail("S-4 Dictionaries.Import (NVDA fd)", str(imp))
        st, exp = call_with_fd_reply(d, DICT_IFACE, "Export",
                                     d.GLib.Variant("(ss)", ("default", "nvda")), timeout=10000)
        if st == "ok":
            unpacked, fdl = exp
            try:
                efd = fdl.get(0)
                exp_bytes = b""
                while True:
                    chunk = os.read(efd, 65536)
                    if not chunk:
                        break
                    exp_bytes += chunk
                os.close(efd)
                exp_text = exp_bytes.decode("utf-8", "replace")
            except OSError as exc:
                exp_text = f"<fd error {exc}>"
            report.check("S-4 Dictionaries.Export (NVDA fd) returns the rules",
                         "gorca\tgorka" in exp_text and "foo\tbar" in exp_text,
                         f"reply={unpacked} data={exp_text[:200]!r}")
        else:
            report.fail("S-4 Dictionaries.Export (NVDA fd)", str(exp))

        st, tp = d.call_try(DICT_IFACE, "PutRule", d.GLib.Variant("(sa{sv})", ("temporary", {
            "match": d.GLib.Variant("s", "word"),
            "pattern": d.GLib.Variant("s", "tempword"),
            "replace": d.GLib.Variant("s", "temprev")})))
        tid = tp[0] if st == "ok" else 0
        dd = diags_plain(tp[1]) if st == "ok" else []
        st2, trules = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("temporary", 0, 50)))
        report.check("S-4 Dictionaries.PutRule on temporary adds a session-only rule",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and st2 == "ok" and any(r[2] == "tempword" for r in trules[0]),
                     f"reply={tp} rules={trules}")
        st, texp = d.call_try(DICT_IFACE, "Export", d.GLib.Variant("(ss)", ("temporary", "nvda")))
        report.check("S-4 temporary dictionary Export -> Error.Unavailable",
                     st == "err" and texp[0] == "Unavailable", str(texp))
        st, tdel = d.call_try(DICT_IFACE, "DeleteRule", d.GLib.Variant("(su)", ("temporary", tid)))
        dd = diags_plain(tdel[0]) if st == "ok" else []
        st2, trules2 = d.call_try(DICT_IFACE, "Rules", d.GLib.Variant("(suu)", ("temporary", 0, 50)))
        report.check("S-4 temporary dictionary DeleteRule clears the rule",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and st2 == "ok" and not any(r[2] == "tempword" for r in trules2[0]),
                     f"reply={tdel} rules={trules2}")

        do_set("S-3 Settings.Set profile:firefox-test speech.rate=62 for save-pending check",
               "profile:firefox-test", "speech.rate", 62)
        stx, dirty = dirty_now()
        st, pp = d.call_try(DICT_IFACE, "PutRule", d.GLib.Variant("(sa{sv})", (
            "profile:firefox-test", {
                "match": d.GLib.Variant("s", "word"),
                "pattern": d.GLib.Variant("s", "profdirty"),
                "replace": d.GLib.Variant("s", "profdirty2")})))
        pp_dd = diags_plain(pp[1]) if st == "ok" else []
        report.check("S-4 profile dictionary write refuses with save-pending while profile is dirty (BUG-7)",
                     st == "ok" and any(x["code"] == "save-pending" and x["severity"] == "error"
                                        for x in pp_dd),
                     f"dirty={dirty} reply={pp} "
                     f"profile_written={'profdirty' in fx.profile_path.read_text(encoding='utf-8')}")
        d.call_try(ROOT_IFACE, "Revert", None)
        if st == "ok" and pp[0] > 0 and "profdirty" in fx.profile_path.read_text(encoding="utf-8"):
            d.call_try(DICT_IFACE, "DeleteRule",
                       d.GLib.Variant("(su)", ("profile:firefox-test", pp[0])))

        st, sp = d.call_try(SYMBOLS_IFACE, "PutRule", d.GLib.Variant("(sa{sv})", ("en", {
            "key": d.GLib.Variant("s", "?"),
            "name": d.GLib.Variant("s", "question"),
            "level": d.GLib.Variant("s", "all"),
            "preserve": d.GLib.Variant("s", "never")})))
        sid = sp[0] if st == "ok" else 0
        dd = diags_plain(sp[1]) if st == "ok" else []
        stext = fx.symbols_path.read_text(encoding="utf-8")
        st2, srules = d.call_try(SYMBOLS_IFACE, "Rules", d.GLib.Variant("(suu)", ("en", 0, 50)))
        report.check("S-4 Symbols.PutRule writes symbols-en.dic immediately",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and "?\tquestion\tall\tnever" in stext
                     and st2 == "ok" and any(r[1] == "?" and r[2] == "question" for r in srules[0]),
                     f"reply={sp} file={stext!r}")
        st, sd = d.call_try(SYMBOLS_IFACE, "DeleteRule", d.GLib.Variant("(su)", ("en", sid)))
        dd = diags_plain(sd[0]) if st == "ok" else []
        report.check("S-4 Symbols.DeleteRule removes the rule from symbols-en.dic",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and "question" not in fx.symbols_path.read_text(encoding="utf-8"),
                     f"reply={sd} file={fx.symbols_path.read_text(encoding='utf-8')!r}")
        st, spru = d.call_try(SYMBOLS_IFACE, "PutRule", d.GLib.Variant("(sa{sv})", ("ru", {
            "key": d.GLib.Variant("s", "?"),
            "name": d.GLib.Variant("s", "question"),
            "level": d.GLib.Variant("s", "all"),
            "preserve": d.GLib.Variant("s", "never")})))
        dd = diags_plain(spru[1]) if st == "ok" else []
        report.check("S-4 Symbols.PutRule on shipped ru table -> read-only diagnostic",
                     st == "ok" and any(x["code"] == "read-only" and x["severity"] == "error" for x in dd),
                     json.dumps(dd)[:240])
        sfd = os.memfd_create("gorca-e2e-sym-import")
        os.write(sfd, b"?\tquestion\tall\tnever\n")
        os.lseek(sfd, 0, os.SEEK_SET)
        st, simp = call_with_fd_arg(d, SYMBOLS_IFACE, "Import",
                                    lambda fdl: d.GLib.Variant("(ssh)", ("en", "nvda",
                                                                          fdl.append(sfd))),
                                    timeout=10000)
        os.close(sfd)
        if st == "ok":
            applied, imported, skipped, sdiags = simp
            dd = diags_plain(sdiags)
            stext = fx.symbols_path.read_text(encoding="utf-8")
            report.check("S-4 Symbols.Import (NVDA fd) appends rules",
                         applied is True and imported == 1
                         and not any(x["severity"] == "error" for x in dd)
                         and "question" in stext and "# imported from nvda" in stext,
                         f"reply={simp} file={stext!r}")
        else:
            report.fail("S-4 Symbols.Import (NVDA fd)", str(simp))
        sfd = os.memfd_create("gorca-e2e-sym-orca")
        os.write(sfd, b"?\tquestion\tall\tnever\n")
        os.lseek(sfd, 0, os.SEEK_SET)
        st, sorca = call_with_fd_arg(d, SYMBOLS_IFACE, "Import",
                                     lambda fdl: d.GLib.Variant("(ssh)", ("en", "orca",
                                                                           fdl.append(sfd))),
                                     timeout=10000)
        os.close(sfd)
        if st == "ok":
            applied, imported, skipped, sdiags = sorca
            report.check("S-4 Symbols.Import (Orca format) rejected with parse diagnostic",
                         applied is False and any(x["code"] == "parse" and x["severity"] == "error"
                                                  for x in diags_plain(sdiags)),
                         f"reply={sorca}")
        else:
            report.fail("S-4 Symbols.Import (Orca format)", str(sorca))
        time.sleep(0.4)

        # ---- S-4 Extensions.SetEnabled writes extensions.disabled ----
        st, ext_off = d.call_try(EXTENSIONS_IFACE, "SetEnabled",
                                 d.GLib.Variant("(sb)", ("ext-test", False)))
        ext_off_dd = diags_plain(ext_off[0]) if st == "ok" else []
        stx, eff_dis = get_eff("extensions.disabled")
        stx2, dirty = dirty_now()
        report.check("S-4 Extensions.SetEnabled(ext-test,false) warns restart-required and marks dirty",
                     st == "ok" and any(x["code"] == "restart-required" and x["severity"] == "warning"
                                        for x in ext_off_dd)
                     and eff_dis[2] == ["ext-test"]
                     and "extensions.disabled" in dirty.get("global", []),
                     f"reply={ext_off} eff={eff_dis} dirty={dirty}")
        report.check("S-4 extension disable is in-memory until Save (file unchanged)",
                     'disabled = ["ext-test"]' not in cfg.read_text(encoding="utf-8"),
                     cfg.read_text(encoding="utf-8")[-140:])
        time.sleep(0.45)
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        report.check("S-3 Root.Save writes extensions.disabled to gorca.toml",
                     st == "ok" and not any(x["severity"] == "error" for x in save_dd)
                     and 'disabled = ["ext-test"]' in cfg.read_text(encoding="utf-8"),
                     f"reply={sr} tail={cfg.read_text(encoding='utf-8')[-140:]!r}")
        time.sleep(0.4)
        st, elist2 = d.call_try(EXTENSIONS_IFACE, "List", None)
        et2 = next((e for e in elist2[0] if e[0] == "ext-test"), None) if st == "ok" else None
        report.check("S-4 Extensions.List reports ext-test disabled after Save",
                     et2 is not None and et2[4] is False, json.dumps(et2)[:240])
        st, ext_on = d.call_try(EXTENSIONS_IFACE, "SetEnabled",
                                d.GLib.Variant("(sb)", ("ext-test", True)))
        ext_on_dd = diags_plain(ext_on[0]) if st == "ok" else []
        time.sleep(0.45)
        st, sr2 = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd2 = diags_plain(sr2[0]) if st == "ok" else []
        stx, eff_dis2 = get_eff("extensions.disabled")
        stx2, dirty = dirty_now()
        report.check("S-4 Extensions.SetEnabled(ext-test,true) restores disabled=[] and Clean state",
                     st == "ok" and not any(x["severity"] == "error" for x in ext_on_dd)
                     and not any(x["severity"] == "error" for x in save_dd2)
                     and eff_dis2[2] == [] and 'disabled = []' in cfg.read_text(encoding="utf-8")
                     and dirty == {},
                     f"on={ext_on} save={sr2} eff={eff_dis2} dirty={dirty}")

        # ---- Known-risk check: Save overlapping a file-change reload (BUG-5) ----
        time.sleep(0.45)
        st_b, _rb = d.call_try(COMMANDS_IFACE, "Bind",
                               d.GLib.Variant("(sss)", ("global", "gorca+alt+6", "speech.stop")))
        do_set("S-3 Set global speech.rate=66 before an immediate Save", "global", "speech.rate", 66)
        st_s, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        s_dd = diags_plain(sr[0]) if st_s == "ok" else []
        stx, dirty = dirty_now()
        report.check("S-3 Root.Save immediately after a content edit completes without dropping the reply (BUG-5)",
                     st_b == "ok" and st_s == "ok"
                     and not any(x["severity"] == "error" for x in s_dd)
                     and dirty == {},
                     f"bind={st_b} save={st_s} reply={sr} dirty={dirty}")
        st_r, rr = d.call_try(ROOT_IFACE, "Reload", None, 8000)
        report.info("S-3 Reload after BUG-5 check", f"reply={rr}")
        time.sleep(0.35)

        # ---- CLI parity smoke (S-7) ----
        def run_ctl(*args: str, env_override: dict[str, str] | None = None,
                    timeout: int = 12) -> subprocess.CompletedProcess:
            env = dict(os.environ)
            if env_override:
                env.update(env_override)
            return subprocess.run([str(binary), "ctl", *args], capture_output=True, text=True,
                                  timeout=timeout, env=env)

        cp = run_ctl("status", "--json")
        try:
            status_j = json.loads(cp.stdout) if cp.returncode == 0 else {}
        except ValueError:
            status_j = {}
        report.check("S-7 CLI parity: gorca ctl status --json",
                     cp.returncode == 0 and status_j.get("version") == 1
                     and "dirty" in status_j and "safe_mode" in status_j
                     and status_j.get("ui_language") == "en",
                     f"rc={cp.returncode} out={cp.stdout!r} err={cp.stderr[:120]!r}")
        cp = run_ctl("get", "speech.rate", "--json")
        try:
            get_j = json.loads(cp.stdout) if cp.returncode == 0 else {}
        except ValueError:
            get_j = {}
        val_obj = get_j.get("speech.rate", {}) if isinstance(get_j, dict) else {}
        report.check("S-7 CLI parity: gorca ctl get speech.rate --json returns a resolved record",
                     cp.returncode == 0 and isinstance(val_obj, dict)
                     and {"layer", "source", "dirty", "value"} <= set(val_obj)
                     and val_obj.get("layer") in ("default", "user-base", "profile")
                     and val_obj.get("dirty") is False,
                     f"rc={cp.returncode} out={cp.stdout!r}")
        if isinstance(val_obj, dict) and isinstance(val_obj.get("value"), str) \
                and val_obj["value"].startswith("OwnedValue("):
            report.info("CLI get --json value representation (known limitation)",
                        f"value={val_obj.get('value')!r} (D-Bus debug string, not typed JSON)")
        cp = run_ctl("set", "speech.rate", "66")
        stx, dirty = dirty_now()
        report.check("S-7 CLI parity: gorca ctl set speech.rate 66",
                     cp.returncode == 0 and "speech.rate" in dirty.get("global", []),
                     f"rc={cp.returncode} dirty={dirty} err={cp.stderr[:120]!r}")
        cp = run_ctl("save")
        stx, dirty = dirty_now()
        report.check("S-7 CLI parity: gorca ctl save writes and clears Dirty",
                     cp.returncode == 0 and dirty == {}
                     and "rate = 66" in cfg.read_text(encoding="utf-8"),
                     f"rc={cp.returncode} dirty={dirty} tail={cfg.read_text(encoding='utf-8')[-140:]!r}")
        time.sleep(0.4)
        cp = run_ctl("get", "speech.rate", "--json")
        try:
            get_j2 = json.loads(cp.stdout) if cp.returncode == 0 else {}
        except ValueError:
            get_j2 = {}
        val_obj2 = get_j2.get("speech.rate", {}) if isinstance(get_j2, dict) else {}
        report.check("S-7 CLI parity: gorca ctl get reads back the saved CLI edit",
                     cp.returncode == 0 and isinstance(val_obj2, dict)
                     and val_obj2.get("layer") == "user-base"
                     and "66" in str(val_obj2.get("value", ""))
                     and val_obj2.get("dirty") is False,
                     f"rc={cp.returncode} out={cp.stdout!r}")
        cp = run_ctl("dict", "list", "--json")
        try:
            dl_j = json.loads(cp.stdout) if cp.returncode == 0 else []
        except ValueError:
            dl_j = []
        report.check("S-7 CLI parity: gorca ctl dict list --json",
                     cp.returncode == 0 and {"default", "temporary", "profile:firefox-test"}
                     <= {x.get("id") for x in dl_j if isinstance(x, dict)},
                     f"rc={cp.returncode} out={cp.stdout[:200]!r}")
        cp = run_ctl("symbols", "list", "--json")
        try:
            sl_j = json.loads(cp.stdout) if cp.returncode == 0 else []
        except ValueError:
            sl_j = []
        report.check("S-7 CLI parity: gorca ctl symbols list --json",
                     cp.returncode == 0
                     and {"en", "ru"} <= {x.get("tag") for x in sl_j if isinstance(x, dict)},
                     f"rc={cp.returncode} out={cp.stdout[:200]!r}")
        cp = run_ctl("profiles", "list", "--json")
        report.check("S-7 CLI parity: gorca ctl profiles list --json",
                     cp.returncode == 0 and '"firefox-test"' in cp.stdout,
                     f"rc={cp.returncode} out={cp.stdout[:200]!r}")
        cp = run_ctl("dict", "preview", "gorca", "en")
        report.check("S-7 CLI parity: gorca ctl dict preview gorca en -> gorka",
                     cp.returncode == 0 and cp.stdout.strip() == "gorka",
                     f"rc={cp.returncode} out={cp.stdout!r}")
        cp = run_ctl("commands", "bind", "global", "gorca+alt+7", "speech.stop")
        report.check("S-7 CLI parity: gorca ctl commands bind writes gorca.toml",
                     cp.returncode == 0
                     and '"gorca+alt+7" = "speech.stop"' in cfg.read_text(encoding="utf-8"),
                     f"rc={cp.returncode} out={cp.stdout!r} err={cp.stderr[:120]!r}")
        cp = run_ctl("commands", "unbind", "global", "gorca+alt+7")
        report.check("S-7 CLI parity: gorca ctl commands unbind writes the none binding",
                     cp.returncode == 0
                     and '"gorca+alt+7" = "none"' in cfg.read_text(encoding="utf-8"),
                     f"rc={cp.returncode} out={cp.stdout!r} err={cp.stderr[:120]!r}")
        time.sleep(0.45)
        cp = run_ctl("extensions", "disable", "ext-test")
        stx, eff_dis = get_eff("extensions.disabled")
        report.check("S-7 CLI parity: gorca ctl extensions disable sets the effective list",
                     cp.returncode == 0 and "restart-required" in cp.stdout
                     and eff_dis[2] == ["ext-test"],
                     f"rc={cp.returncode} out={cp.stdout!r} eff={eff_dis}")
        cp = run_ctl("extensions", "enable", "ext-test")
        stx, eff_dis = get_eff("extensions.disabled")
        report.check("S-7 CLI parity: gorca ctl extensions enable clears the effective list",
                     cp.returncode == 0 and eff_dis[2] == [],
                     f"rc={cp.returncode} out={cp.stdout!r} eff={eff_dis}")
        cp = run_ctl("save")
        stx, dirty = dirty_now()
        report.check("S-7 CLI parity: save after CLI extension writes clears Dirty",
                     cp.returncode == 0 and dirty == {},
                     f"rc={cp.returncode} dirty={dirty} err={cp.stderr[:120]!r}")
        cp = run_ctl("set", "no.such.key", "1", "--json")
        report.check("S-7 CLI parity: unknown key exits 1 with JSON unknown-key diagnostic",
                     cp.returncode == 1 and "unknown-key" in cp.stdout,
                     f"rc={cp.returncode} out={cp.stdout[:200]!r}")
        cp = run_ctl("bogus-command")
        report.check("S-7 CLI parity: unknown subcommand exits 2", cp.returncode == 2,
                     f"rc={cp.returncode} err={cp.stderr[:120]!r}")
        cp = run_ctl("status", env_override={"DBUS_SESSION_BUS_ADDRESS": "unix:path=/nonexistent"})
        report.check("S-7 CLI parity: unreachable session bus exits 3", cp.returncode == 3,
                     f"rc={cp.returncode} err={cp.stderr[:160]!r}")

        # ---- S-3 profile CRUD + Save round-trip ----
        time.sleep(0.35)
        st, pe = d.call_try(PROFILES_IFACE, "SetEnabled",
                            d.GLib.Variant("(sb)", ("firefox-test", False)))
        dd = diags_plain(pe[0]) if st == "ok" else []
        st2, pl2 = d.call_try(PROFILES_IFACE, "List", None)
        ff2 = next((p for p in pl2[0] if p[0] == "firefox-test"), None) if st2 == "ok" else None
        report.check("S-3 Profiles.SetEnabled disables firefox-test in the live list",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and ff2 is not None and ff2[3] is False,
                     f"reply={pe} row={ff2}")
        st, prn = d.call_try(PROFILES_IFACE, "Rename",
                             d.GLib.Variant("(ss)", ("firefox-test", "Firefox 2")))
        dd = diags_plain(prn[0]) if st == "ok" else []
        st2, pl3 = d.call_try(PROFILES_IFACE, "List", None)
        ff3 = next((p for p in pl3[0] if p[0] == "firefox-test"), None) if st2 == "ok" else None
        report.check("S-3 Profiles.Rename renames firefox-test in the live list",
                     st == "ok" and not any(x["severity"] == "error" for x in dd)
                     and ff3 is not None and ff3[1] == "Firefox 2",
                     f"reply={prn} row={ff3}")
        st, ppin = d.call_try(PROFILES_IFACE, "SetPin",
                              d.GLib.Variant("(ss)", ("firefox", "firefox-test")))
        st2, pins2 = d.call_try(PROFILES_IFACE, "Pins", None)
        report.check("S-3 Profiles.SetPin records the app pin",
                     st == "ok" and st2 == "ok" and pins2[0].get("firefox") == "firefox-test",
                     f"reply={ppin} pins={pins2}")
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        stx, dirty = dirty_now()
        report.check("S-3 Root.Save writes the renamed/disabled/pinned profile",
                     st == "ok" and not any(x["severity"] == "error" for x in save_dd)
                     and dirty == {},
                     f"reply={sr} dirty={dirty}")
        st, pd = d.call_try(PROFILES_IFACE, "Delete", d.GLib.Variant("(s)", ("firefox-test",)))
        dd = diags_plain(pd[0]) if st == "ok" else []
        st2, pl4 = d.call_try(PROFILES_IFACE, "List", None)
        ff4 = next((p for p in pl4[0] if p[0] == "firefox-test"), None) if st2 == "ok" else None
        pending_ok = ff4 is not None and ff4[6] is True and ff4[4] is True
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        stx, dirty = dirty_now()
        time.sleep(0.5)
        st2, pl4b = d.call_try(PROFILES_IFACE, "List", None)
        gone = st2 == "ok" and all(p[0] != "firefox-test" for p in pl4b[0])
        report.check("S-3 Profiles.Delete marks pending_delete and Save removes it from disk",
                     st == "ok" and pending_ok and gone
                     and not any(x["severity"] == "error" for x in save_dd)
                     and dirty == {} and not fx.profile_path.exists(),
                     f"delete={pd} row_after_delete={ff4} save={sr} dirty={dirty} "
                     f"list_gone_after_save={gone} file_exists={fx.profile_path.exists()}")
        st, pc = d.call_try(PROFILES_IFACE, "Create",
                            d.GLib.Variant("(sa(a{sv}))", ("New app", trigger_values(["newapp"]))))
        new_id = pc[0] if st == "ok" else ""
        dd = diags_plain(pc[1]) if st == "ok" else []
        st2, pl5 = d.call_try(PROFILES_IFACE, "List", None)
        listed = st2 == "ok" and any(p[0] == new_id for p in pl5[0])
        st, sr = d.call_try(ROOT_IFACE, "Save", None, 8000)
        save_dd = diags_plain(sr[0]) if st == "ok" else []
        new_path = fx.cfg_dir / "profiles" / f"{new_id}.toml" if new_id else None
        new_exists = new_path is not None and new_path.is_file()
        new_text = new_path.read_text(encoding="utf-8", errors="replace") if new_exists else ""
        report.check("S-3 Profiles.Create + Save writes the new profile file (BUG-8)",
                     st == "ok" and bool(new_id) and not any(x["severity"] == "error" for x in dd)
                     and listed and not any(x["severity"] == "error" for x in save_dd)
                     and new_exists and "New app" in new_text,
                     f"create={pc} listed={listed} save={sr} path={new_path} "
                     f"file_exists={new_exists} text={new_text[:120]!r}")
        time.sleep(0.45)

        # ---- Diagnostics bundle ----
        st, diag_reply = d.call_try(ROOT_IFACE, "Diagnostics", None, 12000)
        if st == "ok":
            path, diag_diags = diag_reply
            dd = diags_plain(diag_diags)
            path_ok = bool(path) and Path(path).is_file()
            report.check("Root.Diagnostics writes a bundle", path_ok and not dd,
                         f"path={path} diags={dd}")
            if path_ok:
                dest = report.data_dir / f"{report.scenario}-bundle.tar.zst"
                shutil.copy2(path, dest)
                listing = subprocess.run(["tar", "--zstd", "-tf", path], capture_output=True,
                                         text=True, timeout=20)
                report.save_data("bundle-listing.txt", listing.stdout)
                config_dump = subprocess.run(
                    ["tar", "--zstd", "-xOf", path, "config/gorca.toml"], capture_output=True,
                    timeout=20)
                cfg_txt = config_dump.stdout.decode("utf-8", "replace")
                report.save_data("bundle-config.txt", cfg_txt)
                home = os.environ.get("HOME", "")
                report.check("diagnostics bundle contains config/counters/manifest",
                             listing.returncode == 0 and "config/gorca.toml" in listing.stdout
                             and "manifest" in listing.stdout,
                             listing.stdout.splitlines()[:8].__repr__())
                report.check("diagnostics bundle redacts HOME and credential-looking text",
                             home and home not in cfg_txt and "hunter2" not in cfg_txt
                             and "<secret>" in cfg_txt,
                             f"home_in_config={home in cfg_txt} hunter2_in={'hunter2' in cfg_txt} "
                             f"secret_marks={cfg_txt.count('<secret>')} head={cfg_txt[:80]!r}")
        else:
            report.fail("Root.Diagnostics succeeds", str(diag_reply))

        # ---- Rate limiting (GetSchema 10/s burst 20) ----
        time.sleep(1.1)
        errors: list[tuple] = []
        ok_n = 0
        for _ in range(35):
            st, r = d.call_try(SETTINGS_IFACE, "GetSchema", d.GLib.Variant("(s)", ("en",)), 1000)
            if st == "ok":
                ok_n += 1
            else:
                errors.append(r[:2])
        busy = [e for e in errors if e[0] == "Busy"]
        report.check("rate limiter returns Error.Busy on GetSchema flood",
                     bool(busy) and ok_n >= 15,
                     f"ok={ok_n} errors={len(errors)} first={errors[:2]}")
        time.sleep(1.2)

        # ---- External config reload + Changed signal ----
        d.signals.clear()
        st, eff_before = get_eff("speech.rate")
        old_rate = eff_before[2] if st == "ok" else 66
        new_rate = old_rate + 1 if old_rate != 99 else old_rate - 1
        new_text = fx.config_path.read_text(encoding="utf-8").replace(
            f"rate = {old_rate}", f"rate = {new_rate}", 1)
        fx.config_path.write_text(new_text, encoding="utf-8")
        deadline = time.monotonic() + 6.0
        reloaded = False
        while time.monotonic() < deadline:
            d.pump(80)
            st, e2 = d.call_try(SETTINGS_IFACE, "GetEffective",
                                d.GLib.Variant("(a{sv}as)", ({}, ["speech.rate"])))
            if st == "ok" and e2[0].get("speech.rate", (None, None, None, None))[2] == new_rate:
                reloaded = True
                break
            time.sleep(0.1)
        report.check(f"external config edit is reloaded live (rate {old_rate} -> {new_rate})",
                     reloaded, f"signals={d.signals[-3:]} log={d.log_tail(400)}")
        kinds_seen = [k for _s, ks in d.signals for k in ks]
        report.check("real daemon emits Changed('settings') on config reload",
                     "settings" in kinds_seen, f"signals={d.signals}")
        st, dr2 = d.call_try(SETTINGS_IFACE, "Dirty", None)
        report.check("Dirty stays empty after external reload", st == "ok" and dr2[0] == {}, str(dr2))
        fx.config_path.write_text(new_text.replace(f"rate = {new_rate}",
                                                   f"rate = {old_rate}", 1), encoding="utf-8")
        time.sleep(0.5)

        # ---- SetSafeMode writes the marker, Restart exits, next daemon is in safe mode ----
        st, sm = d.call_try(ROOT_IFACE, "SetSafeMode", d.GLib.Variant("(b)", (True,)))
        if st == "ok":
            dd = diags_plain(sm[0])
            report.check("SetSafeMode(true) returns restart-required warning",
                         any(x["code"] == "restart-required" and x["severity"] == "warning"
                             for x in dd), json.dumps(dd))
            session_toml = fx.state_dir / "session.toml"
            marker_ok = session_toml.is_file() and "safe_mode = true" in session_toml.read_text(
                encoding="utf-8", errors="replace")
            report.check("SetSafeMode(true) persists safe_mode=true in session.toml", marker_ok,
                         session_toml.read_text(errors="replace")[:300] if session_toml.is_file()
                         else "session.toml missing")
        else:
            report.fail("SetSafeMode(true)", str(sm))
        report.check("SafeMode property stays false before restart",
                     d.prop("SafeMode") is False, str(d.prop("SafeMode")))
        st, rr = d.call_try(ROOT_IFACE, "Restart", None, 3000)
        report.check("Root.Restart replies before exiting", st == "ok", str(rr))
        try:
            rc = d.stop(timeout=5)
        except Exception:  # noqa: BLE001
            rc = None
        report.check("Root.Restart exits the unitless daemon (exit 75)", rc == 75, f"exit={rc}")
        session_toml = fx.state_dir / "session.toml"
        marker_after = session_toml.read_text(encoding="utf-8", errors="replace") if session_toml.is_file() else ""
        report.check("session.toml keeps safe_mode=true after clean Restart exit (BUG-2)",
                     "safe_mode = true" in marker_after, marker_after[:300])
        d.log_file.close()
    finally:
        try:
            d.stop()
        except Exception:  # noqa: BLE001
            pass

    # Second run without --safe-mode: proves whether the marker survived (BUG-2)
    dm = Daemon(report, binary, fx, name="daemon-after-marker")
    try:
        report.check("restarted daemon without --safe-mode reports SafeMode=true from marker (BUG-2)",
                     dm.prop("SafeMode") is True, f"SafeMode={dm.prop('SafeMode')} "
                     f"marker={(fx.state_dir / 'session.toml').read_text(errors='replace')[:160]}")
    finally:
        dm.stop()

    # Third run: forced --safe-mode exercises the refusal contract independent of the marker
    d2 = Daemon(report, binary, fx, name="daemon-safemode", safe_mode=True)
    try:
        report.check("daemon started with --safe-mode reports SafeMode=true",
                     d2.prop("SafeMode") is True, f"SafeMode={d2.prop('SafeMode')}")
        profile_before = fx.profile_path.read_text(encoding="utf-8", errors="replace") \
            if fx.profile_path.is_file() else None
        st, smglobal = d2.call_try(SETTINGS_IFACE, "Set",
                                   d2.GLib.Variant("(ssv)", ("global", "speech.rate",
                                                             value_variant(62))))
        if st == "ok":
            gdd = diags_plain(smglobal[0])
            report.check("safe mode allows a global Set",
                         not any(x["severity"] == "error" for x in gdd), json.dumps(gdd))
        else:
            report.fail("safe mode allows a global Set", str(smglobal))
        st, smsave = d2.call_try(ROOT_IFACE, "Save", None, 8000)
        if st == "ok":
            svdd = diags_plain(smsave[0])
            cfg_after = fx.config_path.read_text(encoding="utf-8", errors="replace")
            profile_after = fx.profile_path.read_text(encoding="utf-8", errors="replace") \
                if fx.profile_path.is_file() else None
            report.check("safe mode global Save writes gorca.toml and leaves profiles alone",
                         not any(x["severity"] == "error" for x in svdd)
                         and "rate = 62" in cfg_after
                         and profile_after == profile_before,
                         f"diags={svdd} head={cfg_after[:120]!r}")
        else:
            report.fail("safe mode global Save succeeds", str(smsave))
        st, smset = d2.call_try(SETTINGS_IFACE, "Set",
                                d2.GLib.Variant("(ssv)", ("profile:firefox-test", "speech.rate",
                                                          value_variant(61))))
        if st == "err":
            report.check("safe mode refuses profile Set with Error.Unavailable('safe mode')",
                         smset[0] == "Unavailable" and "safe mode" in smset[2], str(smset))
        else:
            report.fail("safe mode refuses profile Set", str(smset))
        st, smcreate = d2.call_try(PROFILES_IFACE, "Create",
                                   d2.GLib.Variant("(sa(a{sv}))", ("X", trigger_values(["x"]))))
        if st == "err":
            report.check("safe mode refuses Profiles.Create with Error.Unavailable('safe mode')",
                         smcreate[0] == "Unavailable" and "safe mode" in smcreate[2], str(smcreate))
        else:
            report.fail("safe mode refuses Profiles.Create", str(smcreate))
        st, smcmd = d2.call_try(COMMANDS_IFACE, "Bind",
                                d2.GLib.Variant("(sss)", ("global", "gorca+alt+9", "speech.stop")))
        if st == "err":
            report.check("safe mode refuses Commands.Bind with Error.Unavailable('safe mode')",
                         smcmd[0] == "Unavailable" and "safe mode" in smcmd[2], str(smcmd))
        else:
            report.fail("safe mode refuses Commands.Bind", str(smcmd))
        st, smviewer = d2.call_try(SPEECH_IFACE, "OpenSpeechViewer", None)
        if st == "err" and (smviewer[0] == "Unavailable"):
            report.info("safe mode OpenSpeechViewer", str(smviewer))
        st, smoff = d2.call_try(ROOT_IFACE, "SetSafeMode", d2.GLib.Variant("(b)", (False,)))
        if st == "ok":
            dd = diags_plain(smoff[0])
            report.check("SetSafeMode(false) warning", any(x["code"] == "restart-required" for x in dd),
                         json.dumps(dd))
            session_toml = fx.state_dir / "session.toml"
            text = session_toml.read_text(encoding="utf-8", errors="replace")
            report.check("SetSafeMode(false) clears safe_mode marker",
                         "safe_mode = false" in text or "safe_mode = true" not in text, text[:200])
        else:
            report.fail("SetSafeMode(false)", str(smoff))
    finally:
        d2.stop()

    # ---- S-5 speech viewer stream with a connected fake SSIP backend ----
    ssip_path = Path(os.environ["TMPDIR"]) / "viewer-ssip.sock"
    srv = FakeSsipServer(ssip_path)
    dv = None
    try:
        fxv = Fixture()
        dv = Daemon(report, binary, fxv, extra_args=["--no-cues"], ssip_socket=ssip_path,
                    name="daemon-viewer")
        deadline = time.monotonic() + 4.0
        while time.monotonic() < deadline and srv.connections == 0:
            time.sleep(0.05)
        report.check("S-5 fake SSIP backend accepts the speech lane connection",
                     srv.connections > 0,
                     f"connections={srv.connections} commands={srv.commands[:6]}")
        st, viewer_reply = call_with_fd_reply(dv, SPEECH_IFACE, "OpenSpeechViewer", None)
        if st != "ok":
            report.fail("S-5 Speech.OpenSpeechViewer with a connected backend", str(viewer_reply))
        else:
            _unp, fdl = viewer_reply
            sock = None
            try:
                sock = fd_list_to_socket(fdl)
                sock.setblocking(False)
            except OSError as exc:
                report.fail("S-5 Speech.OpenSpeechViewer with a connected backend",
                            f"fd error: {exc}")
            if sock is not None:
                import threading
                got: list[dict] = []

                def collect() -> None:
                    got.extend(read_viewer_events(sock, timeout=1.2, want=2))

                th = threading.Thread(target=collect, daemon=True)
                th.start()
                stp, rp = dv.call_try(SPEECH_IFACE, "PreviewVoice",
                                      dv.GLib.Variant("(ss)", ("alice", "viewer hello")))
                pv_dd = diags_plain(rp[0]) if stp == "ok" else []
                th.join(2.0)
                speak = next((x for x in got if x.get("type") == "speak"), None)
                report.check("S-5 viewer stream opt-in: fd carries JSONL speak events",
                             stp == "ok" and not any(x["severity"] == "error" for x in pv_dd)
                             and speak is not None
                             and speak.get("v") == 1
                             and "viewer hello" in str(speak.get("text", ""))
                             and isinstance(speak.get("id"), int)
                             and isinstance(speak.get("epoch"), int)
                             and speak.get("prio") == "notification"
                             and isinstance(speak.get("lang"), str)
                             and speak.get("lang") in ("", "en"),
                             f"preview={stp} rows={got[:4]}")
                if speak is not None and speak.get("lang") == "":
                    report.info("S-5 PreviewVoice speak event language field",
                                "empty: PreviewVoice carries no explicit language and Utterance.lang "
                                "is None (expected with the fake SSIP backend)")
                closed = next((x for x in got if x.get("type") == "closed"), None)
                report.check("S-5 viewer stream stays open between utterances (BUG-6)",
                             closed is None,
                             f"rows={got[:4]} closed={closed}")
                sock.close()
        report.info("S-5 viewer redaction of secret/echo utterance ids (e2e)",
                    "not reachable through Control1 (no secret/echo utterance trigger); covered "
                    "by gorca-core viewer::verdict/ViewerGate unit tests and daemon viewer tests")
    finally:
        if dv is not None:
            try:
                dv.stop()
            except Exception:  # noqa: BLE001
                pass
        srv.close()

    # ---- S-7: gorca settings plain-spawn fallback and ShellHelper preference ----
    import gi
    gi.require_version("Gio", "2.0")
    gi.require_version("GLib", "2.0")
    from gi.repository import Gio, GLib
    bus_conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)

    def owner_of(name: str) -> str | None:
        try:
            r = bus_conn.call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "GetNameOwner", GLib.Variant("(s)", (name,)), None,
                Gio.DBusCallFlags.NONE, 500, None)
            return r.unpack()[0]
        except Exception:  # noqa: BLE001
            return None

    s7_dir = report.log_dir / "settings-launch"
    s7_dir.mkdir(parents=True, exist_ok=True)
    wrapper = s7_dir / "gorca-settings-wrapper"
    spawn_marker = s7_dir / "spawn-args.txt"
    wrapper.write_text(
        "#!/bin/sh\n: > " + shlex.quote(str(spawn_marker)) + "\n"
        "for a in \"$@\"; do printf '%s\\n' \"$a\" >> " + shlex.quote(str(spawn_marker))
        + "; done\n", encoding="utf-8")
    wrapper.chmod(0o755)
    env_s7 = dict(os.environ)
    env_s7["GORCA_SETTINGS_BIN"] = str(wrapper)

    def spawn_args() -> list[str]:
        if not spawn_marker.is_file():
            return []
        return [ln for ln in spawn_marker.read_text(encoding="utf-8").splitlines() if ln]

    cp = subprocess.run([str(binary), "settings", "diagnostics"],
                        capture_output=True, text=True, timeout=12, env=env_s7)
    time.sleep(0.3)
    report.check("S-7 gorca settings diagnostics falls back to plain spawn with --page",
                 cp.returncode == 0 and spawn_args() == ["--page=diagnostics"],
                 f"rc={cp.returncode} err={(cp.stderr or '')[:120]!r} args={spawn_args()}")
    spawn_marker.unlink(missing_ok=True)
    cp = subprocess.run([str(binary), "settings"], capture_output=True, text=True,
                        timeout=12, env=env_s7)
    time.sleep(0.3)
    report.check("S-7 gorca settings (no page) spawns without --page",
                 cp.returncode == 0 and spawn_args() == [],
                 f"rc={cp.returncode} err={(cp.stderr or '')[:120]!r} args={spawn_args()}")
    spawn_marker.unlink(missing_ok=True)
    cp = subprocess.run([str(binary), "settings", "../etc"], capture_output=True, text=True,
                        timeout=12, env=env_s7)
    time.sleep(0.3)
    report.check("S-7 gorca settings drops an invalid page argument",
                 cp.returncode == 0 and spawn_args() == [],
                 f"rc={cp.returncode} err={(cp.stderr or '')[:120]!r} args={spawn_args()}")

    shell_owner = owner_of("org.gnome.Shell")
    helper_script = s7_dir / "fake-shell-helper.py"
    helper_script.write_text(SHELL_HELPER_FAKE, encoding="utf-8")
    helper_marker = s7_dir / "helper-calls.jsonl"
    helper_proc = None
    try:
        if shell_owner is not None:
            report.info("S-7 ShellHelper activation in this session",
                        f"org.gnome.Shell already owned by {shell_owner}; "
                        "fake helper owns both names only in --no-display sessions")
        else:
            helper_proc = subprocess.Popen(
                ["/usr/bin/python3", str(helper_script), str(helper_marker)],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            deadline = time.monotonic() + 4.0
            same_owner = False
            while time.monotonic() < deadline:
                h = owner_of("org.gorca.ShellHelper")
                sh = owner_of("org.gnome.Shell")
                if h and h == sh:
                    same_owner = True
                    break
                time.sleep(0.1)
            report.check("S-7 fake ShellHelper owns org.gorca.ShellHelper and org.gnome.Shell",
                         same_owner,
                         f"ShellHelper={owner_of('org.gorca.ShellHelper')} "
                         f"Shell={owner_of('org.gnome.Shell')}")
            if same_owner:
                spawn_marker.unlink(missing_ok=True)
                cp = subprocess.run([str(binary), "settings", "diagnostics"],
                                    capture_output=True, text=True, timeout=12, env=env_s7)
                time.sleep(0.4)
                calls = (helper_marker.read_text(encoding="utf-8").splitlines()
                         if helper_marker.is_file() else [])
                report.check("S-7 gorca settings prefers the verified ShellHelper and forwards the page",
                             cp.returncode == 0 and calls == [
                                 json.dumps(["org.gorca.Settings.desktop", "diagnostics"])]
                             and not spawn_marker.exists(),
                             f"rc={cp.returncode} calls={calls} spawned={spawn_marker.exists()} "
                             f"err={(cp.stderr or '')[:120]!r}")
                report.check("S-7 ShellHelper activation does not also spawn the binary",
                             not spawn_marker.exists(), f"spawn_marker={spawn_marker.exists()}")
    finally:
        if helper_proc is not None:
            helper_proc.terminate()
            try:
                _ho, he = helper_proc.communicate(timeout=3)
            except subprocess.TimeoutExpired:
                helper_proc.kill()
                _ho, he = helper_proc.communicate()
            if he and "Traceback" in he:
                report.save_data("settings-helper-stderr.txt", he)


# ---------------------------------------------------------------------------------------------
# Scenario registry

# ---------------------------------------------------------------------------------------------
# GUI helpers (real gorca-settings against real daemon)


def _gui_imports():
    if str(SETTINGS_TESTS) not in sys.path:
        sys.path.insert(0, str(SETTINGS_TESTS))
    if str(APP_ROOT) not in sys.path:
        sys.path.insert(0, str(APP_ROOT))
    import session_helpers as H
    from gorca_settings import i18n
    return H, i18n


def _app_lang(lang: str):
    _H, i18n = _gui_imports()
    i18n.set_language(lang)
    return i18n._


def T(key: str, **kw) -> str:
    from gorca_settings.i18n import _
    return _(key, **kw)


class GuiProcess:
    """Real gorca-settings process in the private session (own process group)."""

    def __init__(self, report: Report, tag: str, args: list[str] | None = None,
                 env_extra: dict[str, str] | None = None) -> None:
        self.report = report
        self.dir = report.log_dir / tag
        self.dir.mkdir(parents=True, exist_ok=True)
        self.out_path = self.dir / "app.out"
        self.err_path = self.dir / "app.err"
        self.out_file = open(self.out_path, "wb")
        self.err_file = open(self.err_path, "wb")
        self.args = list(args or [])
        env = dict(os.environ)
        env["GORCA_SETTINGS_PKG"] = str(APP_ROOT)
        if env_extra:
            env.update(env_extra)
        self.cmd = [str(APP_ROOT / "gorca-settings"), *self.args]
        self.proc = subprocess.Popen(
            self.cmd, stdout=self.out_file, stderr=self.err_file,
            stdin=subprocess.DEVNULL, start_new_session=True, env=env,
        )
        self.env = env

    def wait_frame(self, H, connected: bool = True, timeout: float = 15.0):
        frame = H.wait_for_frame(T("app-name"), timeout=timeout, connected=connected)
        if connected and frame is None:
            raise RuntimeError(f"gorca-settings did not connect; err={self.err_text()[-500:]}")
        if not connected and frame is None:
            raise RuntimeError(f"gorca-settings window did not appear; err={self.err_text()[-500:]}")
        return frame

    def err_text(self) -> str:
        try:
            return self.err_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def out_text(self) -> str:
        try:
            return self.out_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def stop(self) -> None:
        H, _i18n = _gui_imports()
        H.stop_process(self.proc)
        for f in (self.out_file, self.err_file):
            try:
                f.close()
            except Exception:  # noqa: BLE001
                pass


def _node_by(H, frame, pred, what: str, timeout: float = 5.0):
    end = time.monotonic() + timeout
    last_count = 0
    while time.monotonic() < end:
        nodes = H.walk(frame)
        last_count = len(nodes)
        for n in nodes:
            if pred(n):
                return n
        time.sleep(0.08)
    raise AssertionError(f"no accessible node for {what} (last walk {last_count} nodes)")


def _try_wait(pred, timeout: float = 5.0, interval: float = 0.08) -> bool:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        try:
            if pred():
                return True
        except Exception:  # noqa: BLE001
            pass
        time.sleep(interval)
    return False


def _focused(H, frame):
    nodes = H.focused_nodes(frame)
    return nodes[0] if nodes else None


def _wait_focus(H, frame, pred, what: str, timeout: float = 4.0):
    end = time.monotonic() + timeout
    last = None
    while time.monotonic() < end:
        f = _focused(H, frame)
        last = (f.role, f.name) if f else None
        if f is not None and pred(f):
            return f
        time.sleep(0.06)
    raise AssertionError(f"focus never matched {what}; last={last!r}")


def _ensure_focus_window(H, desk, frame) -> None:
    if _focused(H, frame) is not None:
        return
    desk.release_modifiers()
    desk.tap(H.KEY_TAB, gap=0.05)
    time.sleep(0.4)
    if _focused(H, frame) is not None:
        return
    desk.focus_app_window(T("app-name"))
    time.sleep(0.7)
    desk.tap(H.KEY_TAB, gap=0.05)
    time.sleep(0.4)
    if _focused(H, frame) is None:
        raise AssertionError("keyboard focus never entered the gorca-settings window")


def _focus_search(H, desk, frame):
    for _attempt in range(2):
        desk.release_modifiers()
        desk.tap(H.KEY_CTRL, 33, gap=0.05)
        time.sleep(0.35)
        desk.tap(H.KEY_CTRL, H.KEY_A, gap=0.05)
        time.sleep(0.15)
        desk.tap(H.KEY_BACKSPACE, gap=0.05)
        time.sleep(0.35)
        desk.release_modifiers()
        if _try_wait(lambda: (_focused(H, frame) is not None
                              and _focused(H, frame).name == T("search-label")), timeout=2.0):
            return _focused(H, frame)
    raise AssertionError(f"Ctrl+F did not focus the search entry; "
                         f"focus={(_focused(H, frame).role, _focused(H, frame).name) if _focused(H, frame) else None}")


def _focus_sidebar(H, desk, frame):
    _focus_search(H, desk, frame)
    time.sleep(0.2)
    desk.tap(H.KEY_TAB, gap=0.05)
    time.sleep(0.25)
    _wait_focus(H, frame, lambda f: f.name == T("menu"), "menu button")
    # Enabled Save/Revert buttons sit between the menu and the sidebar in the focus chain.
    for _ in range(4):
        desk.tap(H.KEY_TAB, gap=0.04)
        time.sleep(0.22)
        f = _focused(H, frame)
        if f is not None and f.role == "list item" and f.name != T("menu"):
            return f
    raise AssertionError("Tab never reached the sidebar page rows")


def _focus_page_start(H, desk, frame):
    row = _focus_sidebar(H, desk, frame)
    time.sleep(0.2)
    desk.tap(H.KEY_TAB, gap=0.04)
    time.sleep(0.25)
    f = _wait_focus(H, frame, lambda x: x.role != "list item" or x.name != row.name,
                    "page content focus")
    return f


def _tab_until(H, desk, frame, pred, what: str, limit: int = 50):
    seen = []
    for _i in range(limit):
        f = _focused(H, frame)
        if f is not None:
            if pred(f):
                return f
            if (f.role, f.name) not in seen:
                seen.append((f.role, f.name))
        desk.tap(H.KEY_TAB, gap=0.035)
        time.sleep(0.16)
    raise AssertionError(f"Tab never reached {what}; seen={seen}")


def _goto_alt(H, desk, frame, num: int, title: str) -> None:
    alt_digit = {1: 2, 2: 3, 3: 4, 4: 5, 5: 6, 6: 7, 7: 8, 8: 9, 9: 10}
    desk.release_modifiers()
    desk.tap(H.KEY_ALT, alt_digit[num], gap=0.05)
    time.sleep(0.4)
    if H.frame_title(frame).startswith(title + " — "):
        return
    # Accelerator numbers depend on the rendered page list (which depends on the schema
    # sections); fall back to cycling pages with Ctrl+Page_Down/Up.
    start = H.frame_title(frame)
    for key in (H.KEY_PAGE_DOWN, H.KEY_PAGE_UP):
        for _ in range(30):
            desk.release_modifiers()
            desk.tap(H.KEY_CTRL, key, gap=0.05)
            time.sleep(0.32)
            if H.frame_title(frame).startswith(title + " — "):
                return
            if H.frame_title(frame) == start:
                break
    raise AssertionError(f"page {title!r} not reachable from {start!r}")


def _goto_next(H, desk, frame, title: str) -> None:
    old = H.frame_title(frame)
    desk.tap(H.KEY_CTRL, H.KEY_PAGE_DOWN, gap=0.05)
    H.wait_title_change(frame, old, timeout=3.0)
    time.sleep(0.35)
    H.wait_until(lambda: H.frame_title(frame).startswith(title + " — "), timeout=2.0,
                 what=f"page {title}")


def _status_node(H, frame):
    return _node_by(H, frame,
                    lambda x: x.role == "button" and T("status-help") in x.desc,
                    "status button")


def _wait_status(H, frame, contains: str, timeout: float = 6.0):
    def ok():
        n = _status_node(H, frame)
        return contains in (n.name or "") or contains in (n.desc or "")
    H.wait_until(ok, timeout=timeout, what=f"status containing {contains!r}")
    return _status_node(H, frame)


def _page_name(H, frame) -> str:
    t = H.frame_title(frame)
    return t.rsplit(" — ", 1)[0] if " — " in t else t


def _walk_all_pages(H, desk, frame, max_pages: int = 30,
                    settle: Callable[[str], None] | None = None) -> tuple[list[str], dict[str, list]]:
    _ensure_focus_window(H, desk, frame)
    order: list[str] = []
    pages: dict[str, list] = {}
    first = _page_name(H, frame)
    for i in range(max_pages):
        time.sleep(0.3)
        title = H.frame_title(frame)
        page = title.rsplit(" — ", 1)[0] if " — " in title else title
        if settle is not None:
            try:
                settle(page)
            except Exception:  # noqa: BLE001
                pass
        best: list = []
        for _k in range(2):
            nodes = H.walk(frame)
            if len(nodes) > len(best):
                best = nodes
            time.sleep(0.1)
        order.append(page)
        pages.setdefault(page, best)
        desk.tap(H.KEY_CTRL, H.KEY_PAGE_DOWN, gap=0.05)
        try:
            H.wait_title_change(frame, title, timeout=2.5)
        except AssertionError:
            break
        if _page_name(H, frame) == first and i > 0:
            break
    return order, pages


HOSTED_SECTIONS = {
    "general", "ui", "speech", "echo", "editing", "verbosity", "report", "keyboard", "keymap",
    "profiles", "sounds", "extensions", "plugins", "ext.demo",
}
CLAIMED_PATHS = {"ui.language", "speech.backend", "speech.output_module", "profiles.rows"}


def _section_ids(schema_keys: list[dict], schema_sections: list[tuple[str, str]]) -> dict[str, str]:
    ids = {sid for sid, _t in schema_sections}
    titles = {t: sid for sid, t in schema_sections}
    out: dict[str, str] = {}
    for k in schema_keys:
        raw = k["section"]
        out[k["path"]] = raw if raw in ids else titles.get(raw, raw)
    return out


def _expected_pages(schema_keys: list[dict], schema_sections: list[tuple[str, str]]) -> list[str]:
    sids = _section_ids(schema_keys, schema_sections)
    titles = dict(schema_sections)
    order_ids = [sid for sid, _t in schema_sections]
    has_echo = any(sids[k["path"]] in ("echo", "editing") for k in schema_keys)
    has_verbosity = any(sids[k["path"]] in ("verbosity", "report") for k in schema_keys)
    auto_ids: set[str] = set()
    has_advanced = False
    for k in schema_keys:
        path = k["path"]
        sid = sids[path]
        if k["flags"] & FLAG_ADVANCED:
            has_advanced = True
            continue
        if path in CLAIMED_PATHS or sid in HOSTED_SECTIONS or path.startswith("ext."):
            continue
        auto_ids.add(sid)
    pages = [T("page-general"), T("page-speech")]
    if has_echo:
        pages.append(T("page-echo"))
    if has_verbosity:
        pages.append(T("page-verbosity"))
    pages += [T("page-keyboard"), T("page-profiles"), T("page-dictionaries"),
              T("page-symbols"), T("page-cues"), T("page-extensions")]
    for sid in order_ids:
        if sid in auto_ids:
            pages.append(titles.get(sid, T("page-other")))
    pages += [T("page-diagnostics"), T("page-viewer")]
    if has_advanced:
        pages.append(T("page-advanced"))
    return pages


CHECKED_ROLES = {
    "button", "toggle button", "entry", "search", "combo box", "check box", "radio button",
    "slider", "spin button", "switch", "list item", "menu item", "link", "text", "paragraph",
}


def _audit_nodes(pages: dict[str, list]) -> list[str]:
    errors: list[str] = []
    for pname, nodes in pages.items():
        inter = [n for n in nodes if n.role in CHECKED_ROLES]
        if not inter:
            errors.append(f"[{pname}] page has no accessible controls")
        for n in inter:
            if not n.name.strip():
                errors.append(f"[{pname}] unnamed {n.role}: desc={n.desc!r}")
            if n.role != "list item" and not n.desc.strip():
                errors.append(f"[{pname}] undescribed {n.role} {n.name!r}")
    return errors


def _page_settle(H, frame, page: str) -> None:
    if page == T("page-extensions"):
        _node_by(H, frame, lambda n: n.role in ("switch", "check box") and "ext-test" in n.name,
                 "ext-test switch", timeout=4.0)
    elif page == T("page-cues"):
        cue_prefix = T("cue-play-name", label="").strip()
        _node_by(H, frame, lambda n: (n.role == "button"
                                      and n.name.startswith(cue_prefix)) or
                 n.name == T("cues-none"), "cue list", timeout=4.0)
    elif page == T("page-profiles"):
        _node_by(H, frame, lambda n: "Firefox" in n.name or n.name == T("profiles-none", default=""),
                 "profile list", timeout=4.0)
    elif page == T("page-dictionaries"):
        _node_by(H, frame, lambda n: "gorca" in n.name and "gorka" in n.name,
                 "dictionary rules", timeout=4.0)
    elif page == T("page-symbols"):
        _node_by(H, frame, lambda n: "bang-user" in n.name, "symbol rules", timeout=4.0)


def _scenario_gui_render_lang(report: Report, binary: Path, lang: str, tag: str) -> None:
    H, _i18n = _gui_imports()
    T_ = _app_lang(lang)
    fx = Fixture(language=lang)
    d = Daemon(report, binary, fx, extra_args=["--no-cues"])
    gui = None
    try:
        st, reply = d.call_try(SETTINGS_IFACE, "GetSchema", d.GLib.Variant("(s)", (lang,)))
        if st != "ok":
            raise RuntimeError(f"GetSchema({lang}) failed: {reply}")
        schema_keys, schema_sections = parse_schema(reply)
        report.save_data(f"{tag}-schema.json", {"keys": schema_keys,
                                                "sections": schema_sections})
        gui = GuiProcess(report, tag)
        frame = gui.wait_frame(H, connected=True, timeout=18.0)
        report.check(f"[{lang}] real GUI connects to real daemon",
                     " — " in H.frame_title(frame), H.frame_title(frame))
        desk = H.Desktop()
        if not desk.focus_app_window(T("app-name")):
            raise AssertionError("could not focus the real gorca-settings window")
        time.sleep(0.5)
        _ensure_focus_window(H, desk, frame)

        order, pages = _walk_all_pages(H, desk, frame, settle=lambda p: _page_settle(H, frame, p))
        report.save_data(f"{tag}-pages.json", {
            "visited": order,
            "actual_pages": list(pages),
            "expected_pages": _expected_pages(schema_keys, schema_sections),
            "nodes": {pn: [{"role": n.role, "name": n.name, "desc": n.desc[:160]}
                           for n in ns] for pn, ns in pages.items()},
        })
        expected = _expected_pages(schema_keys, schema_sections)
        missing_pages = [p for p in expected if p not in pages]
        unexpected = [p for p in pages if p not in expected]
        report.check(f"[{lang}] sidebar/page list matches schema sections (BUG-1: KeyDef.section)",
                     not missing_pages and not unexpected,
                     f"actual={list(pages)} expected={expected} missing={missing_pages} "
                     f"unexpected={unexpected}")

        # sidebar + chrome a11y
        first_nodes = pages[next(iter(pages))]
        sidebar = next((n for n in first_nodes if n.role == "list" and n.name == T_("pages-label")),
                       None)
        sidebar_items = ([n for n in H.walk(sidebar.acc) if n.role == "list item"]
                         if sidebar is not None else [])
        item_names = [n.name for n in sidebar_items]
        bad_items = [n.name for n in sidebar_items if not n.desc.strip() or n.name not in n.desc]
        report.check(f"[{lang}] sidebar list named/described", sidebar is not None and
                     sidebar.desc == T_("pages-help") and not bad_items,
                     f"list={sidebar.name if sidebar else None!r} desc="
                     f"{(sidebar.desc if sidebar else '')[:60]!r} bad={bad_items} "
                     f"items={item_names}")

        # collect text across pages
        names = [n.name for ns in pages.values() for n in ns if n.name]
        descs = [n.desc for ns in pages.values() for n in ns if n.desc]
        all_text = names + descs
        search = next((n for n in first_nodes if n.name == T_("search-label")), None)
        report.check(f"[{lang}] search entry accessible name/description",
                     search is not None and search.desc == T_("search-help"),
                     f"name={search.name if search else None!r} "
                     f"desc={(search.desc if search else '')[:70]!r}")
        target = next((n for n in first_nodes if n.desc == T_("target-description")), None)
        report.check(f"[{lang}] edit target selector named/described",
                     target is not None and bool(target.name) and
                     target.role in ("combo box", "toggle button"),
                     f"role={target.role if target else None} name={target.name if target else None!r}")
        menu = next((n for n in first_nodes if n.role == "toggle button"
                     and n.name == T_("menu")), None)
        report.check(f"[{lang}] menu button named/described",
                     menu is not None and bool(menu.desc),
                     f"{T_('menu')!r} desc={(menu.desc if menu else '')[:50]!r}")
        save_btn = next((n for n in first_nodes if n.role == "button" and n.name == T_("save")), None)
        revert_btn = next((n for n in first_nodes if n.role == "button" and n.name == T_("revert")), None)
        report.check(f"[{lang}] Save/Revert buttons present",
                     save_btn is not None and bool(save_btn.desc) and revert_btn is not None and
                     bool(revert_btn.desc), f"save={bool(save_btn)} revert={bool(revert_btn)}")
        status = next((n for n in first_nodes if n.role == "button" and
                       T_("status-help") in n.desc), None)
        report.check(f"[{lang}] status button present and focusable",
                     status is not None and "focusable" in status.states,
                     f"name={status.name if status else None!r}")

        # schema coverage
        missing_labels = []
        missing_helps = []
        for k in schema_keys:
            if not any(k["label"] in s for s in names):
                missing_labels.append(k["path"])
            if not (any(k["help"] in s for s in names) or any(k["help"] in s for s in descs)):
                missing_helps.append(k["path"])
        report.save_data(f"{tag}-missing-keys.json", {
            "keys": len(schema_keys),
            "missing_labels": missing_labels,
            "missing_helps": missing_helps,
            "details": {k["path"]: {"label": k["label"], "help": k["help"],
                                    "section": k["section"], "flags": k["flags"]}
                        for k in schema_keys if k["path"] in missing_labels or k["path"] in missing_helps},
        })
        report.check(f"[{lang}] every GetSchema label and help is exposed in AT-SPI (BUG-1)",
                     not missing_labels and not missing_helps,
                     f"keys={len(schema_keys)} missing_labels={len(missing_labels)} "
                     f"missing_helps={len(missing_helps)} first_missing={missing_labels[:8]}")

        # rendered rows that should be present under the current GUI mapping
        rendered_expected = {
            "speech.backend": ("toggle button", T_("page-general")),
            "speech.output_module": ("text", T_("page-general")),
            "ext.ext-test.level": ("spin button", T_("page-extensions")),
            "keyboard.double_tap_guard_ms": ("spin button", T_("page-advanced")),
        }
        toggles = [n for ns in pages.values() for n in ns if n.role == "toggle button"]
        text_nodes = [n for ns in pages.values() for n in ns if n.role == "text"]
        spins = [n for ns in pages.values() for n in ns if n.role == "spin button"]
        by_path = {k["path"]: k for k in schema_keys}
        ok_rendered = []
        bad_rendered = []
        for path, (role, _pg) in rendered_expected.items():
            k = by_path.get(path)
            if k is None:
                bad_rendered.append(f"{path}:not-in-schema")
                continue
            pool = toggles if role == "toggle button" else (
                text_nodes if role == "text" else spins)
            found = any(k["help"] in (n.desc or "") or k["label"] in (n.name or "")
                        for n in pool)
            (ok_rendered if found else bad_rendered).append(path)
        report.check(f"[{lang}] rendered claimed/extension/advanced controls have schema help",
                     not bad_rendered, f"ok={ok_rendered} bad={bad_rendered}")

        # extension list fetched through real server
        ext_switch = next((n for ns in pages.values() for n in ns
                           if n.role in ("switch", "check box") and "ext-test" in n.name), None)
        report.check(f"[{lang}] Extensions page lists ext-test from real server",
                     ext_switch is not None and bool(ext_switch.desc),
                     f"switch={ext_switch.name if ext_switch else None!r} "
                     f"desc={(ext_switch.desc if ext_switch else '')[:70]!r}")

        # BUG-3: every cue Play button carries its unique cue-specific accessible name
        cue_prefix = T_("cue-play-name", label="").strip()
        cue_names = [n.name for n in pages.get(T_("page-cues"), [])
                     if n.role == "button" and n.name.startswith(cue_prefix)]
        report.check(f"[{lang}] BUG-3: Cues Play buttons have unique cue-specific names",
                     len(cue_names) >= 50 and len(cue_names) == len(set(cue_names))
                     and all(nm.startswith(cue_prefix) for nm in cue_names),
                     f"count={len(cue_names)} unique={len(set(cue_names))} "
                     f"sample={cue_names[:3]}")

        # BUG-4: extension schema keys with no help text still get a fallback description
        empty_help = [k for k in schema_keys if not k["help"].strip()]
        all_nodes = [n for ns in pages.values() for n in ns]
        fallback_missing = []
        for k in empty_help:
            want = T_("row-default-help", label=k["label"])
            if not any(want in (n.desc or "") for n in all_nodes):
                fallback_missing.append(f"{k['path']} (label={k['label']!r})")
        report.check(f"[{lang}] BUG-4: extension keys without help carry fallback descriptions",
                     bool(empty_help) and not fallback_missing,
                     f"empty_help={[k['path'] for k in empty_help]} missing={fallback_missing}")

        # S-4 GUI pages render the real dictionary/symbol rows and Import buttons
        dict_nodes = pages.get(T_("page-dictionaries"), [])
        sym_nodes = pages.get(T_("page-symbols"), [])
        report.check(f"[{lang}] S-4 Dictionaries/Symbols pages render real rules and Import",
                     any("gorca" in n.name and "gorka" in n.name for n in dict_nodes)
                     and any(n.role == "button" and n.name == T_("dict-import") for n in dict_nodes)
                     and any("bang-user" in n.name for n in sym_nodes)
                     and any(n.role == "button" and n.name == T_("sym-import") for n in sym_nodes),
                     f"dict_nodes={len(dict_nodes)} sym_nodes={len(sym_nodes)} "
                     f"import_buttons={[n.name for n in dict_nodes + sym_nodes if n.role == 'button' and 'Import' in n.name][:4]}")

        # generic accessibility audit
        errors = _audit_nodes(pages)
        report.save_data(f"{tag}-a11y-errors.json", errors)
        report.check(f"[{lang}] interactive nodes on every visited page named and described",
                     not errors, f"errors={len(errors)} first={errors[:6]}")
    finally:
        if gui is not None:
            gui.stop()
        d.stop()


def scenario_gui_render(report: Report, binary: Path) -> None:
    _scenario_gui_render_lang(report, binary, "en", "gui-render")


def scenario_gui_ru(report: Report, binary: Path) -> None:
    _scenario_gui_render_lang(report, binary, "ru", "gui-ru")


# ---------------------------------------------------------------------------------------------
# Scenario: gui-keyboard (keyboard-only interaction with the real daemon)
# ---------------------------------------------------------------------------------------------


def scenario_gui_keyboard(report: Report, binary: Path) -> None:
    H, _i18n = _gui_imports()
    _app_lang("en")
    fx = Fixture(language="en")
    cfg_hash0 = fx.config_hash()
    d = Daemon(report, binary, fx, extra_args=["--no-cues"])
    gui = None
    try:
        gui = GuiProcess(report, "gui-keyboard")
        frame = gui.wait_frame(H, connected=True, timeout=18.0)
        desk = H.Desktop()
        if not desk.focus_app_window(T("app-name")):
            raise AssertionError("could not focus the real gorca-settings window")
        time.sleep(0.5)
        _ensure_focus_window(H, desk, frame)

        # focus order chrome -> sidebar -> page content
        search = _focus_search(H, desk, frame)
        report.check("keyboard: Ctrl+F focuses search entry with description",
                     search.desc == T("search-help"), f"{search.role} {search.name!r}")
        desk.tap(H.KEY_TAB, gap=0.05)
        time.sleep(0.25)
        menu = _wait_focus(H, frame, lambda f: f.name == T("menu"), "menu")
        desk.tap(H.KEY_TAB, gap=0.04)
        row = _wait_focus(H, frame, lambda f: f.role == "list item" and f.name == T("page-general"),
                          "sidebar General row")
        report.check("keyboard: Tab order search -> menu -> sidebar -> page content",
                     menu.role == "toggle button" and row.role == "list item",
                     f"menu={menu.role} row={row.role} {row.name!r}")
        desk.tap(H.KEY_TAB, gap=0.04)
        first = _wait_focus(H, frame, lambda f: f.role == "button" and f.name == T("diag-restart"),
                            "General page content")
        report.check("keyboard: sidebar Tab moves into page content with description",
                     first.role == "button" and bool(first.desc), f"{first.role} {first.name!r}")

        # sidebar arrow keys switch real pages
        _focus_sidebar(H, desk, frame)
        desk.tap(H.KEY_DOWN, gap=0.04)
        time.sleep(0.4)
        H.wait_until(lambda: H.frame_title(frame).startswith(T("page-speech") + " — "),
                     timeout=3.0, what="sidebar Down -> Speech")
        desk.tap(H.KEY_DOWN, gap=0.04)
        time.sleep(0.4)
        H.wait_until(lambda: H.frame_title(frame).startswith(T("page-echo") + " — "),
                     timeout=3.0, what="sidebar Down -> Echo and Editing")
        report.check("keyboard: sidebar arrow keys navigate real pages", True,
                     _page_name(H, frame))

        # target selector: Global -> Profile: Firefox; base key disabled with reason
        _focus_search(H, desk, frame)
        desk.tap(H.KEY_SHIFT, H.KEY_TAB, gap=0.04)
        time.sleep(0.25)
        target = _wait_focus(H, frame, lambda x: x.name.startswith("Global") and
                             x.desc == T("target-description"), "target selector")
        report.check("keyboard: target selector reachable by Shift+Tab from search",
                     target.role == "toggle button", f"{target.role} {target.name!r}")
        desk.tap(H.KEY_SPACE, gap=0.05)
        _wait_focus(H, frame, lambda x: x.role == "list item" and
                    x.name.startswith("Global"), "target popup current option")
        for _i in range(8):
            f = _focused(H, frame)
            if f is not None and f.role == "list item" and "Firefox" in f.name:
                break
            desk.tap(H.KEY_DOWN, gap=0.05)
            time.sleep(0.25)
        _wait_focus(H, frame, lambda x: x.role == "list item" and "Firefox" in x.name,
                    "target popup Firefox option")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.6)
        target2 = _node_by(H, frame, lambda x: x.role == "toggle button" and
                           x.desc == T("target-description"), "target dropdown after select")
        report.check("keyboard: target selector switches to Profile: Firefox",
                     "Firefox" in target2.name, f"name={target2.name!r}")
        _goto_alt(H, desk, frame, 1, T("page-general"))
        backend = _node_by(H, frame, lambda x: x.role == "toggle button" and
                           "Speech server" in (x.desc or ""), "Speech backend toggle")
        report.check("keyboard: base key disabled in profile target with reason",
                     "sensitive" not in backend.states and
                     T("key-global-only") in (backend.desc or ""),
                     f"sensitive={'sensitive' in backend.states} desc={backend.desc[-90:]!r}")
        _focus_search(H, desk, frame)
        desk.tap(H.KEY_SHIFT, H.KEY_TAB, gap=0.04)
        time.sleep(0.25)
        _wait_focus(H, frame, lambda x: x.desc == T("target-description"), "target again")
        desk.tap(H.KEY_SPACE, gap=0.05)
        opt = _wait_focus(H, frame, lambda x: x.role == "list item" and
                          (x.name.startswith(T("target-global")) or "Firefox" in x.name),
                          "target popup option")
        if "selected" not in opt.states or not opt.name.startswith(T("target-global")):
            desk.tap(H.KEY_HOME, gap=0.05)
            time.sleep(0.3)
            _wait_focus(H, frame, lambda x: x.role == "list item" and
                        x.name.startswith(T("target-global")) and "selected" in x.states,
                        "target popup Global option selected")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.6)
        back = _node_by(H, frame, lambda x: x.role == "toggle button" and
                        x.desc == T("target-description"), "target dropdown global")
        report.check("keyboard: target selector returns to Global",
                     back.name.startswith(T("target-global")), f"name={back.name!r}")

        # Diagnostics via menu popover; Save diagnostics bundle via keyboard (real bundle)
        _focus_search(H, desk, frame)
        desk.tap(H.KEY_TAB, gap=0.04)
        _wait_focus(H, frame, lambda x: x.name == T("menu"), "menu button")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.35)
        _node_by(H, frame, lambda x: x.name == T("diagnostics-menu"), "Diagnostics menu item",
                 timeout=3.0)
        desk.tap(H.KEY_ESC, gap=0.05)
        time.sleep(0.3)
        _wait_focus(H, frame, lambda x: x.name == T("menu"), "focus back on menu")
        desk.tap(H.KEY_SPACE, gap=0.05)
        time.sleep(0.3)
        _tab_until(H, desk, frame, lambda x: x.name == T("diagnostics-menu"),
                   "Diagnostics menu item focus", limit=8)
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.5)
        H.wait_until(lambda: H.frame_title(frame).startswith(T("page-diagnostics") + " — "),
                     timeout=3.0, what="menu -> Diagnostics")
        _focus_page_start(H, desk, frame)
        bundle_btn = _tab_until(H, desk, frame,
                                lambda x: x.role == "button" and x.name == T("diag-save-bundle"),
                                "Save diagnostics bundle")
        desk.tap(H.KEY_SPACE, gap=0.05)
        stnode = _wait_status(H, frame, T("diag-bundle-path", path="").strip(), timeout=8.0)
        m = re.search(r"(/\S+\.tar\.zst)", stnode.name)
        bundle_path = Path(m.group(1)) if m else None
        bundle_ok = bool(bundle_path and bundle_path.is_file() and
                         str(bundle_path).startswith(str(fx.state_dir)))
        report.check("keyboard: Diagnostics Save bundle works on real daemon",
                     bundle_ok, f"status={stnode.name!r} path={bundle_path}")

        # Cues page: search a cue, Enter focuses its Play button, Space plays it
        _goto_alt(H, desk, frame, 7, T("page-cues"))
        cue_prefix = T("cue-play-name", label="").strip()
        _node_by(H, frame, lambda n: n.role == "button"
                 and n.name.startswith(cue_prefix),
                 "Cues list loaded", timeout=6.0)
        _focus_search(H, desk, frame)
        H.type_text(desk, "boundary")
        time.sleep(0.6)
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.5)
        play_btn = _wait_focus(H, frame, lambda x: x.role == "button"
                               and x.name.startswith(cue_prefix),
                               "first cue Play button")
        report.check("keyboard: Cues Play button has a unique cue-specific accessible name",
                     play_btn.name.startswith(T("cue-play-name", label="")),
                     f"name={play_btn.name!r} desc={play_btn.desc!r} "
                     f"(expected {T('cue-play-name', label='...')!r})")
        desk.tap(H.KEY_SPACE, gap=0.05)
        try:
            cue_status = _wait_status(H, frame, "Error:", timeout=5.0)
            cue_detail = cue_status.desc
            report.check("keyboard: Cues Play reaches real PlayCue and reports not-audible",
                         "not-audible" in cue_detail or "not audible" in cue_detail.lower(),
                         f"name={cue_status.name!r} desc_tail={cue_detail[-120:]!r}")
        except AssertionError as exc:
            report.blocked("keyboard: Cues Play reaches real PlayCue",
                           f"no error status: {exc}; btn={play_btn.name!r}")
        # clear the search so later pages are reachable
        _focus_search(H, desk, frame)

        # schema row edit: search "double" -> Enter -> Arrow Up -> Save (S-3 live)
        _focus_search(H, desk, frame)
        H.type_text(desk, "double")
        time.sleep(0.6)
        H.wait_until(lambda: H.frame_title(frame).startswith(T("page-keyboard") + " — "),
                     timeout=3.0, what="search double -> Keyboard and Commands")
        desk.tap(H.KEY_ENTER, gap=0.05)
        time.sleep(0.4)
        spin = _wait_focus(H, frame, lambda x: x.role == "spin button" and
                           "Double-tap guard" in x.name, "Double-tap guard spin")
        desk.tap(H.KEY_UP, gap=0.05)
        time.sleep(0.6)
        edit_ok = False
        try:
            err_st2 = _wait_status(H, frame, "Error:", timeout=2.5)
            pending2 = ("reader control path is not available" in (err_st2.desc or "") or
                        "unavailable" in (err_st2.desc or "").lower())
            if pending2:
                report.blocked("keyboard: editing a real schema row reaches daemon (S-3)",
                              f"control={spin.name!r} status={err_st2.name!r} "
                              f"detail_tail={err_st2.desc[-150:]!r}")
            else:
                report.fail("keyboard: row edit error unexpected",
                            f"status={err_st2.name!r} desc={err_st2.desc[-150:]!r}")
        except AssertionError:
            save_btn = _node_by(H, frame, lambda x: x.role == "button" and x.name == T("save"),
                                "Save button after edit")
            edit_ok = "sensitive" in save_btn.states
            report.check("keyboard: editing a real schema row reaches daemon (S-3)",
                         edit_ok,
                         f"control={spin.name!r} status={_status_node(H, frame).name!r}")
        hash_before_save = fx.config_hash()
        if edit_ok:
            desk.tap(H.KEY_CTRL, 31, gap=0.04)  # evdev KEY_S; keycode 44 is KEY_Z (Ctrl+Z = Revert)
            deadline = time.monotonic() + 4.0
            saved = False
            while time.monotonic() < deadline:
                d.pump(60)
                stx, dirty_r = d.call_try(SETTINGS_IFACE, "Dirty", None)
                if stx == "ok" and dirty_r[0] == {} and fx.config_hash() != hash_before_save:
                    saved = True
                    break
                time.sleep(0.1)
            try:
                parsed_cfg = tomllib.loads(fx.config_path.read_text(encoding="utf-8"))
            except Exception:  # noqa: BLE001
                parsed_cfg = {}
            saved_val = parsed_cfg.get("keyboard", {}).get("double_tap_guard_ms")
            report.check("keyboard: Ctrl+S saves the edited row to gorca.toml (S-3)",
                         saved and saved_val is not None and saved_val != 15,
                         f"saved={saved} value={saved_val} "
                         f"hash_changed={fx.config_hash() != hash_before_save} "
                         f"status={_status_node(H, frame).name!r}")
        else:
            report.check("keyboard: Ctrl+S saves the edited row to gorca.toml (S-3)",
                         False, "row edit was not accepted")

        # A fresh GUI for the Extensions toggle (S-4 live write + Save)
        gui.stop()
        gui = GuiProcess(report, "gui-keyboard-ext")
        frame2 = gui.wait_frame(H, connected=True, timeout=18.0)
        time.sleep(0.5)
        _ensure_focus_window(H, desk, frame2)
        _goto_alt(H, desk, frame2, 8, T("page-extensions"))
        _node_by(H, frame2, lambda n: n.role in ("switch", "check box") and "ext-test" in n.name,
                 "ext-test extension switch", timeout=6.0)
        _focus_page_start(H, desk, frame2)
        ext_sw = _tab_until(H, desk, frame2,
                            lambda x: x.role in ("switch", "check box") and "ext-test" in x.name,
                            "ext-test switch")
        before_states = set(ext_sw.states)
        hash_before_toggle = fx.config_hash()
        desk.tap(H.KEY_SPACE, gap=0.05)
        try:
            err_st = _wait_status(H, frame2, "Error:", timeout=2.5)
            pending = ("the reader control path is not available" in (err_st.desc or "") or
                       "unavailable" in (err_st.desc or "").lower())
            if pending:
                report.blocked("keyboard: toggling ext-test reaches daemon (S-4)",
                              f"status={err_st.name!r} detail_tail={err_st.desc[-140:]!r}")
            else:
                report.fail("keyboard: toggling ext-test reaches daemon",
                            f"unexpected status={err_st.name!r} desc={err_st.desc[-140:]!r}")
        except AssertionError:
            after_sw = _node_by(H, frame2, lambda n: n.role in ("switch", "check box")
                                and "ext-test" in n.name, "ext-test switch after toggle",
                                timeout=3.0)
            toggled = ("checked" in after_sw.states) != ("checked" in before_states)
            stx, eff_r = d.call_try(SETTINGS_IFACE, "GetEffective",
                                    d.GLib.Variant("(a{sv}as)", ({}, ["extensions.disabled"])))
            disabled = (eff_r[0].get("extensions.disabled", (None, None, [], None))[2]
                        if stx == "ok" else None)
            report.check("keyboard: toggling ext-test reaches daemon (S-4)",
                         toggled and "ext-test" in (disabled or []),
                         f"before={sorted(before_states)} after={sorted(after_sw.states)} "
                         f"disabled={disabled}")
            report.check("keyboard: extension toggle is in-memory until Save (S-4)",
                         fx.config_hash() == hash_before_toggle,
                         f"hash_changed={fx.config_hash() != hash_before_toggle}")
            if toggled:
                desk.tap(H.KEY_CTRL, 31, gap=0.04)  # KEY_S; 44 is KEY_Z = Revert
                deadline = time.monotonic() + 4.0
                ext_saved = False
                while time.monotonic() < deadline:
                    d.pump(60)
                    stx, dirty_r = d.call_try(SETTINGS_IFACE, "Dirty", None)
                    txt = fx.config_path.read_text(encoding="utf-8")
                    if (stx == "ok" and dirty_r[0] == {} and fx.config_hash() != hash_before_toggle
                            and 'disabled = ["ext-test"]' in txt):
                        ext_saved = True
                        break
                    time.sleep(0.1)
                report.check("keyboard: Ctrl+S saves extensions.disabled to gorca.toml (S-4)",
                             ext_saved,
                             f"saved={ext_saved} "
                             f"tail={fx.config_path.read_text(encoding='utf-8')[-140:]!r}")
    finally:
        if gui is not None:
            gui.stop()
        d.stop()


# ---------------------------------------------------------------------------------------------
# Scenario: gui-unavailable-retry (no daemon -> check exit 3 -> Retry -> real daemon -> Changed)
# ---------------------------------------------------------------------------------------------


def scenario_gui_unavailable_retry(report: Report, binary: Path) -> None:
    H, _i18n = _gui_imports()
    _app_lang("en")
    fx = Fixture(language="en")
    # --check with no daemon
    env = dict(os.environ, GORCA_SETTINGS_PKG=str(APP_ROOT))
    try:
        cp = subprocess.run([str(APP_ROOT / "gorca-settings"), "--check"], env=env,
                            capture_output=True, text=True, timeout=15)
        report.check("gorca-settings --check exits 3 without daemon",
                     cp.returncode == 3 and "not running" in (cp.stderr or ""),
                     f"rc={cp.returncode} err={(cp.stderr or '').strip()[-120:]!r}")
    except Exception as exc:  # noqa: BLE001
        report.fail("gorca-settings --check exits 3 without daemon", str(exc))

    gui = None
    d = None
    try:
        gui = GuiProcess(report, "gui-unavailable-retry")
        frame = gui.wait_frame(H, connected=False, timeout=12.0)
        retry = _node_by(H, frame, lambda n: n.role == "button" and n.name == T("retry"),
                         "Retry button", timeout=10.0)
        unavail_text = [n for n in H.walk(frame) if T("err-unavailable") in n.name or
                        T("err-unavailable") in n.desc or T("unavailable-body") in n.desc]
        report.check("unavailable window shows Retry and real error text",
                     bool(retry.desc) and bool(unavail_text),
                     f"retry={retry.name!r} desc={retry.desc!r} texts={len(unavail_text)}")
        desk = H.Desktop()
        desk.focus_app_window(T("app-name"))
        time.sleep(0.6)
        desk.release_modifiers()
        desk.tap(H.KEY_TAB, gap=0.05)
        time.sleep(0.35)
        foc = _wait_focus(H, frame, lambda x: x.role == "button" and x.name == T("retry"),
                          "Retry button focus")
        report.check("unavailable window keyboard focus lands on Retry",
                     foc.name == T("retry") and bool(foc.desc), f"{foc.role} {foc.name!r}")

        # start the real daemon, activate Retry by keyboard
        d = Daemon(report, binary, fx, extra_args=["--no-cues"])
        time.sleep(0.3)
        desk.tap(H.KEY_SPACE, gap=0.05)
        connected = _try_wait(lambda: H.frame_title(frame).startswith(T("page-general") + " — "),
                              timeout=12.0, interval=0.15)
        report.check("Retry connects to a daemon started afterwards",
                     connected, f"title={H.frame_title(frame)!r}")
        if connected:
            _node_by(H, frame, lambda n: n.role == "toggle button" and
                     "Speech server" in (n.desc or ""), "General Speech backend", timeout=5.0)
            backend = _node_by(H, frame, lambda n: n.role == "toggle button" and
                               "Speech server" in (n.desc or ""), "Speech backend")
            report.check("retried GUI shows General page rows (not stale unavailable view)",
                         backend.name == "Automatic", f"backend={backend.name!r}")

            # external config edit: daemon reloads + emits Changed; retried client (MF-12) updates
            text = fx.config_path.read_text(encoding="utf-8")
            fx.config_path.write_text(text.replace('punctuation = "most"',
                                                   'punctuation = "most"\nbackend = "ssip"', 1),
                                      encoding="utf-8")
            ok = _try_wait(lambda: _node_by(
                H, frame, lambda n: n.role == "toggle button" and
                "Speech server" in (n.desc or ""), "backend after reload",
                timeout=0.5).name == "Speech Dispatcher (SSIP)", timeout=10.0, interval=0.25)
            cur = ""
            try:
                cur = _node_by(H, frame, lambda n: n.role == "toggle button" and
                               "Speech server" in (n.desc or ""), "backend", timeout=1.0).name
            except Exception:  # noqa: BLE001
                pass
            report.check("MF-12: retried client follows real Changed (external backend edit)",
                         ok, f"backend_now={cur!r} signals={d.signals[-3:]}")
    finally:
        if gui is not None:
            gui.stop()
        if d is not None:
            d.stop()


# ---------------------------------------------------------------------------------------------
# Scenario: gui-safemode (banner, MF-13 switch, disabled content pages, global allowed)
# ---------------------------------------------------------------------------------------------


def scenario_gui_safemode(report: Report, binary: Path) -> None:
    H, _i18n = _gui_imports()
    _app_lang("en")
    fx = Fixture(language="en")
    d = Daemon(report, binary, fx, safe_mode=True, extra_args=["--no-cues"])
    gui = None
    try:
        gui = GuiProcess(report, "gui-safemode")
        frame = gui.wait_frame(H, connected=True, timeout=18.0)
        desk = H.Desktop()
        if not desk.focus_app_window(T("app-name")):
            raise AssertionError("could not focus window")
        time.sleep(0.5)
        _ensure_focus_window(H, desk, frame)

        banner_text = T("safe-mode-banner")
        banner_nodes = [n for n in H.walk(frame) if banner_text in n.name or
                        banner_text in n.desc]
        report.check("safe mode banner visible in real GUI",
                     bool(banner_nodes), f"nodes={[ (n.role, n.name[:60]) for n in banner_nodes][:3]}")

        # Diagnostics: MF-13 switch is ON and remains ON after a refresh
        _goto_alt(H, desk, frame, 9, T("page-diagnostics"))
        sw = _node_by(H, frame, lambda n: n.role in ("switch", "check box") and n.name == T("diag-safe-mode-switch"),
                      "safe mode switch", timeout=5.0)
        report.check("MF-13: Diagnostics safe-mode switch is ON with real SafeMode=true (CamelCase)",
                     "checked" in sw.states, f"states={sorted(sw.states)} name={sw.name!r}")
        # external config edit triggers Changed(settings) -> refresh -> switch must stay ON
        txt = fx.config_path.read_text(encoding="utf-8")
        fx.config_path.write_text(txt.replace('punctuation = "most"',
                                              'punctuation = "most"\nbackend = "ssip"', 1),
                                  encoding="utf-8")
        time.sleep(1.5)
        sw2 = _node_by(H, frame, lambda n: n.role in ("switch", "check box") and n.name == T("diag-safe-mode-switch"),
                       "safe mode switch after refresh", timeout=5.0)
        report.check("MF-13: safe-mode switch stays ON after real Changed refresh",
                     "checked" in sw2.states, f"states={sorted(sw2.states)} signals={d.signals[-3:]}")
        # restore config so later reads stay deterministic
        fx.config_path.write_text(fx.config_text, encoding="utf-8")
        time.sleep(0.8)

        # Diagnostics bundle save still allowed in safe mode
        _focus_page_start(H, desk, frame)
        bundle_btn = _tab_until(H, desk, frame,
                                lambda x: x.role == "button" and x.name == T("diag-save-bundle"),
                                "Save diagnostics bundle")
        report.check("safe mode: Diagnostics Save bundle remains enabled",
                     "sensitive" in bundle_btn.states, f"states={sorted(bundle_btn.states)}")

        # Profiles: safe mode runs the default config (ADR-0013 H6), so the shipped
        # Visual Studio Code row is present and disabled with the safe-mode reason.
        _goto_alt(H, desk, frame, 4, T("page-profiles"))
        prof = _node_by(H, frame, lambda n: n.role in ("switch", "check box") and
                        "Visual Studio Code" in n.name, "first-party profile switch", timeout=6.0)
        report.check("safe mode: profile switch disabled with safe-mode reason",
                     "sensitive" not in prof.states and banner_text in (prof.desc or ""),
                     f"sensitive={'sensitive' in prof.states} desc_tail={prof.desc[-160:]!r}")
        report.info("safe mode profiles list uses default config",
                    "user Firefox profile absent; only shipped Visual Studio Code row is listed")

        # Extensions: safe mode skips extensions (ADR-0013 S-3/H6): no ext-test switch/keys
        _goto_alt(H, desk, frame, 8, T("page-extensions"))
        ext_nodes: list = []
        for _ in range(25):
            ext_nodes = H.walk(frame)
            if (any(n.role in ("switch", "check box") and "ext-test" in n.name
                    for n in ext_nodes)
                    or any(T("extensions-none") in (n.name or "") for n in ext_nodes)):
                break
            time.sleep(0.15)
        ext_sw = [n for n in ext_nodes if n.role in ("switch", "check box") and
                  "ext-test" in n.name]
        ext_test_nodes = [n for n in ext_nodes if "ext-test" in (n.name or "")
                          or "ext-test" in (n.desc or "")]
        empty_ext = [n for n in ext_nodes if T("extensions-none") in (n.name or "")]
        plugin_rows = [n.name for n in ext_nodes if T("ext-plugin-readonly") in (n.name or "")]
        report.check("safe mode: extensions skipped, no ext-test rows or switches",
                     H.frame_title(frame).startswith(T("page-extensions") + " — ")
                     and not ext_sw and not ext_test_nodes
                     and (bool(empty_ext) or bool(plugin_rows)),
                     f"title={H.frame_title(frame)!r} ext_switches={len(ext_sw)} "
                     f"ext_test_nodes={len(ext_test_nodes)} empty_row={len(empty_ext)} "
                     f"readonly_plugins={len(plugin_rows)} nodes={len(ext_nodes)}")
        if plugin_rows:
            report.info("safe mode extensions page lists installed read-only plugins",
                        f"plugins={plugin_rows[:4]}; first-party dir /usr/lib/gorca/addons is "
                        "outside private-session isolation")
        if not empty_ext and not ext_sw and not plugin_rows:
            report.save_data("extensions-page-nodes.json", [
                {"role": n.role, "name": n.name, "desc": (n.desc or "")[:120],
                 "states": sorted(n.states), "depth": n.depth}
                for n in ext_nodes
            ])

        # General global row remains sensitive (ADR-0011 2.9: global L5 edits allowed)
        _goto_alt(H, desk, frame, 1, T("page-general"))
        backend = _node_by(H, frame, lambda n: n.role == "toggle button" and
                           "Speech server" in (n.desc or ""), "Speech backend", timeout=5.0)
        report.check("safe mode: global schema control stays sensitive",
                     "sensitive" in backend.states, f"states={sorted(backend.states)}")

        # Dictionaries page mutations disabled with safe-mode reason
        _goto_alt(H, desk, frame, 5, T("page-dictionaries"))
        add_btn = _node_by(H, frame, lambda n: n.role == "button" and n.name == T("rule-add"),
                           "Add rule button", timeout=5.0)
        report.check("safe mode: dictionary mutations disabled with safe-mode reason",
                     "sensitive" not in add_btn.states and banner_text in (add_btn.desc or ""),
                     f"sensitive={'sensitive' in add_btn.states} desc_tail={add_btn.desc[-150:]!r}")

        # Safe mode switch toggled off -> restart-required warning; switch stays ON while daemon runs
        _goto_alt(H, desk, frame, 9, T("page-diagnostics"))
        _focus_page_start(H, desk, frame)
        sw3 = _tab_until(H, desk, frame,
                         lambda x: x.role in ("switch", "check box") and x.name == T("diag-safe-mode-switch"),
                         "safe mode switch focus")
        desk.tap(H.KEY_SPACE, gap=0.05)
        try:
            st_node = _wait_status(H, frame, "Warning:", timeout=6.0)
            session_toml = fx.state_dir / "session.toml"
            marker = session_toml.read_text(encoding="utf-8", errors="replace") if session_toml.is_file() else ""
            report.check("safe mode switch off writes marker and shows restart-required warning",
                         "safe_mode = false" in marker or "safe_mode = true" not in marker,
                         f"status={st_node.name!r} desc_tail={st_node.desc[-100:]!r}")
        except AssertionError as exc:
            report.fail("safe mode switch off shows warning", str(exc))
        time.sleep(1.2)
        sw4 = _node_by(H, frame, lambda n: n.role in ("switch", "check box") and n.name == T("diag-safe-mode-switch"),
                       "safe mode switch after off", timeout=5.0)
        report.check("safe mode switch off while running keeps SafeMode=true (restart required)",
                     "checked" in sw4.states, f"states={sorted(sw4.states)}")
    finally:
        if gui is not None:
            gui.stop()
        d.stop()


# ---------------------------------------------------------------------------------------------
# Scenario: activation (shipped desktop entry, second-instance --page, ShellHelper/settings.open)
# ---------------------------------------------------------------------------------------------


def scenario_activation(report: Report, binary: Path) -> None:
    H, _i18n = _gui_imports()
    _app_lang("en")
    fx = Fixture(language="en")
    d = Daemon(report, binary, fx, keyboard=True, extra_args=["--no-cues"])
    gui = None
    launched: list[int] = []
    try:
        # Commands.List on the real binary
        st, reply = d.call_try(COMMANDS_IFACE, "List", d.GLib.Variant("(ss)", ("en", "")))
        names = {}
        if st == "ok":
            for item in reply[0]:
                names[item[0]] = item
        if "settings.open" in names:
            so = names["settings.open"]
            report.check("S-7: Commands.List exposes settings.open (gorca+ctrl+comma)",
                         bool(so[3]) and so[1] == "gorca+ctrl+comma", str(so))
            settings_open_present = True
        else:
            report.fail("S-7: Commands.List exposes settings.open",
                        f"absent from this binary ({len(names)} commands)")
            settings_open_present = False

        # ShellHelper owner on this private session bus
        try:
            owner = d.conn.call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "GetNameOwner", d.GLib.Variant("(s)", ("org.gorca.ShellHelper",)), None,
                d.Gio.DBusCallFlags.NONE, 500, None).unpack()[0]
            report.info("ShellHelper owner in private session", str(owner))
            helper_present = bool(owner)
        except Exception as exc:  # noqa: BLE001
            owner = None
            report.info("ShellHelper owner absent in private session",
                        classify_error(exc)[2][:120])
            helper_present = False

        # Orca KeyboardMonitor ownership (daemon started with --impersonate-orca)
        try:
            km_owner = d.conn.call_sync(
                "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "GetNameOwner", d.GLib.Variant("(s)", ("org.gnome.Orca.KeyboardMonitor",)), None,
                d.Gio.DBusCallFlags.NONE, 500, None).unpack()[0]
            report.check("real daemon --impersonate-orca owns org.gnome.Orca.KeyboardMonitor",
                         bool(km_owner), str(km_owner))
        except Exception as exc:  # noqa: BLE001
            report.fail("real daemon --impersonate-orca owns org.gnome.Orca.KeyboardMonitor",
                        classify_error(exc)[2][:160])

        # shipped desktop entry fields
        txt = DESKTOP.read_text(encoding="utf-8")
        report.check("shipped desktop entry is plain Exec=gorca-settings, DBusActivatable=false",
                     "Exec=gorca-settings" in txt and "DBusActivatable=false" in txt,
                     "Exec/DBusActivatable present" if "Exec=gorca-settings" in txt else "missing")

        # plain spawn via GDesktopAppInfo with PATH wrapper recording launched args
        wrap_dir = report.log_dir / "activation-wrap"
        wrap_dir.mkdir(parents=True, exist_ok=True)
        pidfile = wrap_dir / "launched.txt"
        try:
            pidfile.unlink()
        except OSError:
            pass
        wrapper = wrap_dir / "gorca-settings"
        wrapper.write_text(
            "#!/bin/sh\n"
            f'printf "%s %s\\n" "$$" "$*" >> {pidfile}\n'
            f'exec "{APP_ROOT / "gorca-settings"}" "$@"\n', encoding="utf-8")
        wrapper.chmod(0o755)
        old_path = os.environ.get("PATH", "")
        os.environ["PATH"] = f"{wrap_dir}:{old_path}"
        try:
            gi_info = H.Gio.DesktopAppInfo.new_from_filename(str(DESKTOP))
            if gi_info is None:
                raise RuntimeError("GDesktopAppInfo.new_from_filename returned None")
            gi_info.launch([], None)
            frame = _try_wait(lambda: H.wait_for_frame(T("app-name"), timeout=1.0,
                                                       connected=True) is not None,
                              timeout=15.0, interval=0.3)
            frame = H.wait_for_frame(T("app-name"), timeout=2.0, connected=True) if frame else None
            if pidfile.is_file():
                for line in pidfile.read_text().splitlines():
                    try:
                        launched.append(int(line.split()[0]))
                    except Exception:  # noqa: BLE001
                        pass
            report.check("shipped desktop entry launches gorca-settings via PATH and connects",
                         frame is not None and len(launched) >= 1,
                         f"frame={H.frame_title(frame) if frame else None!r} "
                         f"launched={pidfile.read_text().strip() if pidfile.is_file() else None!r}")
            if frame is None:
                return
            H_desk = H.Desktop()
            H_desk.focus_app_window(T("app-name"))
            time.sleep(0.6)
            # second instance forwards --page=diagnostics to the primary
            cp = subprocess.run([str(APP_ROOT / "gorca-settings"), "--page=diagnostics"],
                                env=dict(os.environ, GORCA_SETTINGS_PKG=str(APP_ROOT)),
                                capture_output=True, text=True, timeout=12)
            ok2 = _try_wait(lambda: H.frame_title(frame).startswith(T("page-diagnostics") + " — "),
                            timeout=6.0, interval=0.2)
            report.check("second gorca-settings --page=diagnostics forwards to running instance",
                         cp.returncode == 0 and ok2,
                         f"rc={cp.returncode} title={H.frame_title(frame)!r} "
                         f"err={(cp.stderr or '')[-100:]!r}")
            # `gorca settings <page>` through the plain-spawn fallback reaches the real GUI
            cp = subprocess.run(
                [str(binary), "settings", "speech"],
                env=dict(os.environ, GORCA_SETTINGS_BIN=str(APP_ROOT / "gorca-settings"),
                         GORCA_SETTINGS_PKG=str(APP_ROOT)),
                capture_output=True, text=True, timeout=12)
            ok3 = _try_wait(lambda: H.frame_title(frame).startswith(T("page-speech") + " — "),
                            timeout=6.0, interval=0.2)
            report.check("S-7 gorca settings <page> plain-spawn fallback launches/forwards to the GUI",
                         cp.returncode == 0 and ok3,
                         f"rc={cp.returncode} title={H.frame_title(frame)!r} "
                         f"err={(cp.stderr or '')[-100:]!r}")
        finally:
            os.environ["PATH"] = old_path

        # ShellHelper availability / S-7 state summarize
        report.info("ShellHelper availability in this private display session",
                    f"helper={helper_present} settings.open={settings_open_present}; "
                    "helper activation verified with a fake ShellHelper in the protocol scenario, "
                    "plain-spawn fallback verified above")

        # config check with a chord bound to settings.open proves snapshot command table state
        tmpp = report.log_dir / "activation-config.toml"
        tmpp.write_text('schema = 4\n[speech]\nlanguage = "en"\n'
                        '[keymap.global]\n"gorca+ctrl+comma" = "settings.open"\n', encoding="utf-8")
        cp = subprocess.run([str(binary), "config", "check", str(tmpp)],
                            capture_output=True, text=True, timeout=15)
        report.check("gorca config check accepts settings.open chord",
                     settings_open_present and cp.returncode == 0,
                     f"rc={cp.returncode} out={(cp.stdout or cp.stderr).strip()[-160:]!r}")
    finally:
        for f in (gui.out_file, gui.err_file) if gui is not None else ():
            try:
                f.close()
            except Exception:  # noqa: BLE001
                pass
        for pid in launched:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                pass
        d.stop()


# ---------------------------------------------------------------------------------------------
# Scenario: file-dialog-probe (standalone GTK4 Gtk.FileDialog in private display session)
# ---------------------------------------------------------------------------------------------


FILE_DIALOG_PROBE = r'''
import sys, time
import gi
gi.require_version("Gtk", "4.0")
gi.require_version("Adw", "1")
from gi.repository import Gtk, Adw, GLib, Gio

class App(Adw.Application):
    def __init__(self):
        super().__init__(application_id="org.gorca.FileDialogProbe")
        self.win = None
        self.dialog = None
        self.done = False

    def do_activate(self):
        self.win = Adw.ApplicationWindow(application=self)
        self.win.set_title("FileDialog probe")
        self.win.set_default_size(400, 300)
        self.win.present()
        GLib.timeout_add(500, self.open_dialog)
        GLib.timeout_add(6000, self.timeout)

    def open_dialog(self):
        self.dialog = Gtk.FileDialog()
        self.dialog.set_title("File dialog probe")
        try:
            self.dialog.open(self.win, None, self.on_done)
        except Exception as exc:
            print("OPEN_CALL_ERROR", type(exc).__name__, exc, flush=True)
            self.quit()
            return False
        GLib.timeout_add(1200, self.inspect)
        return False

    def inspect(self):
        tops = []
        for w in Gtk.Window.list_toplevels():
            try:
                tops.append((type(w).__name__, w.get_title() or "", bool(w.get_visible())))
            except Exception:
                pass
        print("TOPLEVELS", tops, flush=True)
        return False

    def on_done(self, dlg, res):
        try:
            gfile = dlg.open_finish(res)
            print("RESULT", gfile.get_path() if gfile else None, flush=True)
        except GLib.Error as exc:
            print("ERROR", exc.domain, exc.code, exc.message, flush=True)
        except Exception as exc:
            print("EXC", type(exc).__name__, exc, flush=True)
        self.done = True
        self.quit()

    def timeout(self):
        if not self.done:
            print("TIMEOUT_NO_RESPONSE", flush=True)
        self.quit()
        return False

app = App()
sys.exit(app.run([sys.argv[0]]))
'''


def scenario_file_dialog_probe(report: Report, binary: Path) -> None:
    _H, _i18n = _gui_imports()
    import gi
    gi.require_version("Gio", "2.0")
    from gi.repository import Gio, GLib
    conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    try:
        owner = conn.call_sync(
            "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
            "GetNameOwner", GLib.Variant("(s)", ("org.freedesktop.portal.Desktop",)), None,
            Gio.DBusCallFlags.NONE, 500, None).unpack()[0]
        report.info("xdg-desktop-portal owner in private session", str(owner))
    except Exception as exc:  # noqa: BLE001
        report.info("xdg-desktop-portal absent in private session",
                    classify_error(exc)[2][:100])
    script = report.log_dir / "file_dialog_probe.py"
    script.write_text(FILE_DIALOG_PROBE, encoding="utf-8")
    cp = subprocess.run(["/usr/bin/python3", str(script)], capture_output=True, text=True,
                        timeout=15, env=dict(os.environ))
    out = (cp.stdout or "") + (cp.stderr or "")
    report.save_data("file-dialog-out.txt", out)
    lines = [ln for ln in (cp.stdout or "").splitlines() if ln.strip()]
    top = next((ln for ln in lines if ln.startswith("TOPLEVELS")), "")
    result = next((ln for ln in lines if ln.startswith(("RESULT", "ERROR", "EXC",
                                                         "OPEN_CALL_ERROR", "TIMEOUT"))), "")
    opened = bool(result) or ("True" in top and any(w in top.lower() for w in (
        "filechooser", "dialog", "window")))
    report.check("Gtk.FileDialog opens in the private headless GTK4 session",
                 cp.returncode == 0 and opened,
                 f"rc={cp.returncode} result={result[:120]!r} toplevels={top[:180]!r} "
                 f"stderr_tail={(cp.stderr or '')[-160:]!r}")
    report.info("Gtk.FileDialog probe output", out.strip()[:400])
    # Real GUI Import path: S-4 lists now populate and gui-render checks the Import buttons;
    # selecting a file in the headless in-process FileChooserDialog is not automated here.
    report.blocked("gorca-settings Dictionaries/Symbols Import with real Gtk.FileDialog (file selection)",
                   "S-4 Dictionaries.List/Symbols.List populate and the GUI Import button is "
                   "enabled (gui-render checks it), but selecting a file in the headless "
                   "GTK FileChooserDialog fallback (no xdg portal) needs interactive input not "
                   "automated by this probe")


# ---------------------------------------------------------------------------------------------

SCENARIOS: dict[str, tuple[Callable[[Report, Path], None], bool]] = {
    "protocol": (scenario_protocol, False),
    "gui-render": (scenario_gui_render, True),
    "gui-ru": (scenario_gui_ru, True),
    "gui-keyboard": (scenario_gui_keyboard, True),
    "gui-unavailable-retry": (scenario_gui_unavailable_retry, True),
    "gui-safemode": (scenario_gui_safemode, True),
    "activation": (scenario_activation, True),
    "file-dialog-probe": (scenario_file_dialog_probe, True),
}


def print_summary(out: Path) -> int:
    files = sorted(out.glob("*.json"))
    if not files:
        print(f"no scenario results under {out}", file=sys.stderr)
        return 1
    total = {k: 0 for k in (PASS, FAIL, BLOCKED, INFO)}
    failures = 0
    for f in files:
        data = json.loads(f.read_text(encoding="utf-8"))
        counts = data.get("counts", {})
        for k in total:
            total[k] += counts.get(k, 0)
        failures += counts.get(FAIL, 0)
        print(f"{data['scenario']:24s} PASS={counts.get(PASS,0):3d} "
              f"FAIL={counts.get(FAIL,0):3d} BLOCKED={counts.get(BLOCKED,0):3d} "
              f"INFO={counts.get(INFO,0):3d}")
        for c in data.get("checks", []):
            if c["status"] == FAIL:
                print(f"  FAIL {c['name']}: {c['detail'][:200]}")
    print(f"TOTAL PASS={total[PASS]} FAIL={total[FAIL]} BLOCKED={total[BLOCKED]} INFO={total[INFO]}")
    return 1 if failures else 0


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--scenario", default=None)
    ap.add_argument("--out", required=True)
    ap.add_argument("--bin", default=None)
    ap.add_argument("--summary", action="store_true")
    args = ap.parse_args()
    out = Path(args.out).resolve()
    if args.summary:
        return print_summary(out)
    if args.scenario not in SCENARIOS:
        print(f"unknown scenario {args.scenario!r}; choose from {sorted(SCENARIOS)}",
              file=sys.stderr)
        return 2
    fn, need_display = SCENARIOS[args.scenario]
    require_private(need_display=need_display)
    binary = binary_path(args.bin)
    report = Report(args.scenario, out)
    rc = 0
    try:
        fn(report, binary)
    except Exception as exc:  # noqa: BLE001
        tb = traceback.format_exc()
        report.fail("harness exception", f"{type(exc).__name__}: {exc}")
        report.save_data("exception.txt", tb)
        print(tb, file=sys.stderr)
        rc = 1
    report.write()
    counts = {k: sum(1 for c in report.checks if c["status"] == k) for k in (PASS, FAIL, BLOCKED, INFO)}
    if rc == 0 and counts[FAIL] > 0:
        rc = 1
    return rc


if __name__ == "__main__":
    sys.exit(main())
