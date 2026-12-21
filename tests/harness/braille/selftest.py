"""Self-tests for the braille harness (protocol codec, vr peer, launcher).

Pure tests always run.  The environment test starts a private brltty + vr peer
and drives them with the system python3-brlapi oracle, proving the namespace
wrapper, launcher and peer work without the gorca helper binary.
"""

from __future__ import annotations

import io
import os
import shutil
import struct
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

import braille_proto as proto
from brltty_launcher import BrlttyLauncher, verify_private_namespace
from common import Result
from helper_client import find_helper, which_python_with_brlapi
from vr_peer import VrPeer, parse_dots, parse_output_line, unquote_vr_string


class SelfTestFailure(AssertionError):
    pass


def _expect(condition: bool, message: str) -> None:
    if not condition:
        raise SelfTestFailure(message)


def _test_proto_frames() -> str:
    _expect(proto.encode_hello() == bytes.fromhex("02000000010100"), "hello bytes")
    _expect(proto.encode_ping() == bytes.fromhex("0000000005"), "ping bytes")
    cfg = proto.encode_configure(
        proto.make_config(
            enabled=True,
            display_size=40,
            table_entries=[("en", "en-us-g2.ctb")],
            computer_braille="always",
            dots="8",
            cursor="blink",
            status_cells="both",
            routing_keys=False,
            extended_keys=True,
            ui_lang="ru",
        )
    )
    _expect(cfg[4] == proto.TAG_CLIENT_CONFIGURE, "configure tag")
    _expect(struct.unpack("<I", cfg[:4])[0] == len(cfg) - 5, "configure frame length")
    # Payload: bool, u16 display_size, u16 entries, lang+table, 5 u8 fields, 2 bools, lang
    payload = cfg[5:]
    expect_payload = (
        b"\x01"
        + struct.pack("<H", 40)
        + struct.pack("<H", 1)
        + struct.pack("<H", 2)
        + b"en"
        + struct.pack("<H", 12)
        + b"en-us-g2.ctb"
        + bytes([1, 2, 3, 3])
        + b"\x00\x01"
        + struct.pack("<H", 2)
        + b"ru"
    )
    _expect(payload == expect_payload, "configure payload bytes")
    pres = proto.encode_show(
        proto.make_presentation(
            id=5,
            epoch=12,
            kind="review",
            ui_lang="en",
            regions=[
                proto.make_region(
                    "abc",
                    lang="en",
                    style="literary",
                    join="space",
                    spans=[
                        proto.make_span(
                            (0, 3), {"kind": "linear", "node": (3, 9, 42)}, base=100
                        )
                    ],
                )
            ],
            cursor=(0, 1),
            selection=(0, 0, 2),
            flash=True,
        )
    )
    _expect(pres[4] == proto.TAG_CLIENT_SHOW, "show tag")
    _expect(struct.unpack("<I", pres[:4])[0] == len(pres) - 5, "show frame length")
    _expect(proto.encode_control_refresh() == bytes.fromhex("010000000401"), "refresh bytes")
    _expect(
        proto.encode_control_pan("left", "half") == bytes.fromhex("0300000004000001"),
        "pan bytes",
    )
    return "frames and payloads match protocol v1 layout"


def _build_helper_frame(tag: int, payload: bytes) -> bytes:
    return proto.frame(tag, payload)


def _s(text: str) -> bytes:
    raw = text.encode()
    return struct.pack("<H", len(raw)) + raw


def _test_proto_decode() -> str:
    hello = _build_helper_frame(
        proto.TAG_HELPER_HELLO,
        struct.pack("<H", 1) + b"\x01" + _s("0.8.6") + b"\x01" + _s("3.33.0"),
    )
    msg = proto.decode_helper(hello)
    _expect(
        msg == proto.HelperHello(version=1, brlapi="0.8.6", louis="3.33.0"),
        "hello decode",
    )
    none_hello = _build_helper_frame(
        proto.TAG_HELPER_HELLO, struct.pack("<H", 1) + b"\x00\x00"
    )
    _expect(
        proto.decode_helper(none_hello) == proto.HelperHello(version=1, brlapi=None, louis=None),
        "hello without libs",
    )

    ready_payload = (
        b"\x04"
        + struct.pack("<HHB", 20, 1, 8)
        + _s("vr")
        + _s("Virtual")
    )
    link_msg = proto.decode_helper(_build_helper_frame(proto.TAG_HELPER_STATE, ready_payload))
    _expect(
        link_msg
        == proto.StateMsg(
            link=proto.LinkWire(
                kind="ready", cols=20, rows=1, cell_dots=8, driver="vr", model="Virtual"
            )
        ),
        "ready decode",
    )
    lost = proto.decode_helper(
        _build_helper_frame(proto.TAG_HELPER_STATE, b"\x05" + struct.pack("<Q", 1234))
    )
    _expect(lost == proto.StateMsg(proto.LinkWire(kind="lost", since_ms=1234)), "lost decode")
    disconnected = proto.decode_helper(
        _build_helper_frame(
            proto.TAG_HELPER_STATE, b"\x02" + bytes([3]) + struct.pack("<Q", 500)
        )
    )
    _expect(
        disconnected
        == proto.StateMsg(proto.LinkWire(kind="disconnected", attempt=3, next_ms=500)),
        "disconnected decode",
    )

    key = proto.decode_helper(
        _build_helper_frame(
            proto.TAG_HELPER_KEY, _s("line_down") + b"\x01" + _s("vr") + struct.pack("<Q", 42)
        )
    )
    _expect(key == proto.KeyMsg(key="line_down", driver="vr", at_ms=42), "key decode")
    key_no_driver = proto.decode_helper(
        _build_helper_frame(proto.TAG_HELPER_KEY, _s("refresh") + b"\x00" + struct.pack("<Q", 7))
    )
    _expect(
        key_no_driver == proto.KeyMsg(key="refresh", driver=None, at_ms=7), "key no driver"
    )

    node = (2, 7, 99)
    route_payload = (
        struct.pack("<Q", 5)
        + b"\x01"
        + struct.pack("<HIQ", node[0], node[1], node[2])
        + struct.pack("<IQ", 102, 55)
    )
    route = proto.decode_helper(_build_helper_frame(proto.TAG_HELPER_ROUTE, route_payload))
    _expect(
        route
        == proto.RouteMsg(
            present=5,
            hit=proto.RouteHit(kind="caret", node=node, offset=102),
            at_ms=55,
        ),
        "route caret decode",
    )
    route_none = proto.decode_helper(
        _build_helper_frame(proto.TAG_HELPER_ROUTE, struct.pack("<Q", 5) + b"\x00" + struct.pack("<Q", 9))
    )
    _expect(
        route_none == proto.RouteMsg(present=5, hit=proto.RouteHit(kind="none"), at_ms=9),
        "route none decode",
    )
    route_review = proto.decode_helper(
        _build_helper_frame(
            proto.TAG_HELPER_ROUTE,
            struct.pack("<Q", 5) + b"\x02" + struct.pack("<IIQ", 4, 1, 9),
        )
    )
    _expect(
        route_review
        == proto.RouteMsg(present=5, hit=proto.RouteHit(kind="review", line=4, offset=1), at_ms=9),
        "route review decode",
    )
    route_fixed = proto.decode_helper(
        _build_helper_frame(
            proto.TAG_HELPER_ROUTE,
            struct.pack("<Q", 5)
            + b"\x04"
            + struct.pack("<HIQ", node[0], node[1], node[2])
            + struct.pack("<IQ", 55, 9),
        )
    )
    _expect(
        route_fixed == proto.RouteMsg(present=5, hit=proto.RouteHit(kind="fixed", node=node, offset=55), at_ms=9),
        "route fixed decode",
    )

    shown = proto.decode_helper(
        _build_helper_frame(
            proto.TAG_HELPER_SHOWN, struct.pack("<QQI", 5, 12, 20)
        )
    )
    _expect(shown == proto.ShownMsg(id=5, epoch=12, cells=20), "shown decode")
    notice = proto.decode_helper(
        _build_helper_frame(proto.TAG_HELPER_NOTICE, b"\x00" + _s("bad.ctb") + _s("en-us-g1.ctb"))
    )
    _expect(
        notice
        == proto.NoticeMsg(
            kind="table_fallback", requested="bad.ctb", fallback="en-us-g1.ctb"
        ),
        "table fallback notice decode",
    )
    notice_unavailable = proto.decode_helper(
        _build_helper_frame(proto.TAG_HELPER_NOTICE, b"\x01\x00")
    )
    _expect(
        notice_unavailable == proto.NoticeMsg(kind="unavailable", reason="missing_lib"),
        "unavailable notice decode",
    )
    _expect(
        proto.decode_helper(_build_helper_frame(proto.TAG_HELPER_PONG, b"")) == proto.PongMsg(),
        "pong decode",
    )
    error = proto.decode_helper(
        _build_helper_frame(proto.TAG_HELPER_ERROR, struct.pack("<H", 7) + _s("bad frame"))
    )
    _expect(error == proto.ErrorMsg(code=7, message="bad frame"), "error decode")

    for bad_bytes, exc_type in (
        (b"\x00\x00\x00\x00\x99", proto.CodecUnknownTag),
        (proto.frame(proto.TAG_HELPER_STATE, b"\x09"), proto.CodecOutOfRange),
        (proto.frame(proto.TAG_HELPER_STATE, b"\x04"), proto.CodecTruncated),
        (proto.frame(proto.TAG_HELPER_PONG, b"\x00"), proto.CodecTrailingBytes),
        (bytes.fromhex("ffffff7f85"), proto.CodecFrameTooLarge),
        (b"\x01\x00", proto.CodecTruncated),
    ):
        try:
            proto.decode_helper(bad_bytes)
        except exc_type:
            pass
        else:
            raise SelfTestFailure(f"malformed frame accepted: {bad_bytes!r}")

    stream = io.BytesIO(proto.encode_hello() + proto.encode_ping())
    _expect(proto.read_frame(stream) == (proto.TAG_CLIENT_HELLO, b"\x01\x00"), "read_frame hello")
    _expect(proto.read_frame(stream) == (proto.TAG_CLIENT_PING, b""), "read_frame ping")
    _expect(proto.read_frame(stream) is None, "read_frame EOF")
    try:
        proto.read_frame(io.BytesIO(bytes.fromhex("02000000")))
    except proto.CodecTruncated:
        pass
    else:
        raise SelfTestFailure("truncated read_frame accepted")
    return "all helper message types, errors and stream framing decoded"


def _test_vr_protocol() -> str:
    _expect(parse_dots("") == [0], "empty cell")
    _expect(parse_dots("1|12|14| |8|12345678") == [0x01, 0x03, 0x09, 0, 0x80, 0xFF], "dots parse")
    try:
        parse_dots("1|9")
    except Exception:
        pass
    else:
        raise SelfTestFailure("invalid dot accepted")
    _expect(unquote_vr_string(b'"a \\"b\\" \\\\ \\X41"') == 'a "b" \\ A', "string escapes")
    _expect(unquote_vr_string('"Привет"'.encode()) == "Привет", "utf-8 string")
    line = parse_output_line(
        b'Braille "134578|135| |234|14|1235|15|15|1345| "\r'
    )
    _expect(
        line["kind"] == "braille"
        and line["cells"] == [0xDD, 0x15, 0, 0x0E, 0x09, 0x17, 0x11, 0x11, 0x1D, 0],
        f"braille line parse: {line}",
    )
    _expect(parse_output_line(b'Visual "no screen"') == {
        "kind": "visual",
        "text": "no screen",
        "raw": 'Visual "no screen"',
    }, "visual line parse")
    status = parse_output_line(b'Status "1|12"')
    _expect(status["kind"] == "status" and status["cells"] == [1, 3], "status line parse")
    attr = parse_output_line(b"CSRCOL 4")
    _expect(attr["kind"] == "attribute" and attr["name"] == "CSRCOL" and attr["value"] == 4, "attr")
    _expect(parse_output_line(b"something else")["kind"] == "unknown", "unknown line")
    try:
        parse_output_line(b'Braille "1|no"')
    except Exception:
        pass
    else:
        raise SelfTestFailure("malformed Braille line accepted")
    return "dots/strings/output-line parsing and rejection"


def _test_helper_lookup(tmp_root: str) -> str:
    fake = Path(tmp_root) / "fake-helper"
    fake.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    fake.chmod(0o755)
    old = os.environ.get("GORCA_BRAILLE_HELPER")
    try:
        os.environ["GORCA_BRAILLE_HELPER"] = str(fake)
        found = find_helper()
    finally:
        if old is None:
            os.environ.pop("GORCA_BRAILLE_HELPER", None)
        else:
            os.environ["GORCA_BRAILLE_HELPER"] = old
    _expect(found == fake.resolve(), f"GORCA_BRAILLE_HELPER resolution: {found}")
    return "helper lookup honours GORCA_BRAILLE_HELPER"


def _oracle_env() -> dict[str, str]:
    keys = (
        "PATH",
        "LANG",
        "LC_ALL",
        "HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "TMPDIR",
        "BRLAPI_HOST",
        "BRLAPI_AUTH",
        "CONTROLVT",
    )
    env = {key: os.environ[key] for key in keys if key in os.environ}
    env.setdefault("BRLAPI_HOST", "127.0.0.1")
    env.setdefault("BRLAPI_AUTH", "none")
    env.setdefault("CONTROLVT", "0")
    return env


def _test_environment(root: str) -> tuple[str, dict[str, Any]]:
    verify_private_namespace()
    oracle_py = which_python_with_brlapi()
    if oracle_py is None:
        raise RuntimeError("system python3-brlapi module not available")
    run_dir = os.path.join(root, "env-selftest")
    os.makedirs(run_dir, exist_ok=True)
    launcher = BrlttyLauncher(run_dir)
    peer = VrPeer(launcher.socket_path, cols=20, rows=1)
    oracle: subprocess.Popen[str] | None = None
    metrics: dict[str, Any] = {}
    try:
        launcher.start()
        peer.connect()
        cells = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80] * 2 + [1, 2, 4, 8]
        cells = cells[:20]
        oracle_script = str(Path(__file__).resolve().parent / "bin" / "oracle_brlapi.py")
        oracle = subprocess.Popen(
            [
                oracle_py,
                oracle_script,
                "--cells",
                bytes(cells).hex(),
                "--duration",
                "5",
            ],
            cwd=run_dir,
            env=_oracle_env(),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )
        _expect(oracle.stdout is not None, "oracle stdout")
        lines: list[str] = []
        oracle_cv = threading.Condition()
        oracle_state = {"eof": False}

        def _oracle_reader(stream: Any) -> None:
            for raw_line in stream:
                with oracle_cv:
                    lines.append(raw_line.strip())
                    oracle_cv.notify_all()
            with oracle_cv:
                oracle_state["eof"] = True
                oracle_cv.notify_all()

        threading.Thread(
            target=_oracle_reader, args=(oracle.stdout,), name="oracle-stdout", daemon=True
        ).start()

        def read_oracle_until(predicate, timeout: float) -> bool:
            deadline = time.monotonic() + timeout
            with oracle_cv:
                while True:
                    if any(predicate(line) for line in lines):
                        return True
                    if oracle_state["eof"]:
                        return False
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return False
                    oracle_cv.wait(remaining)

        _expect(read_oracle_until(lambda l: l.startswith("WRITTEN"), 2.0), "oracle wrote dots")
        frame = peer.wait_for_dots(expected=cells, timeout=2.0)
        _expect(frame is not None, "peer did not record written dots")
        _expect(frame is not None and len(frame.cells) == 20, "frame cell count")
        seq_before = peer.frame_count()
        peer.inject_route(3)
        time.sleep(0.05)
        peer.inject_basic("LnDn")
        got_route = read_oracle_until(lambda l: l == "KEY 0x20010003", 2.0)
        got_key = read_oracle_until(lambda l: l == "KEY 0x20000002", 2.0)
        _expect(got_route, f"route key not delivered; oracle lines={lines}")
        _expect(got_key, f"LnDn key not delivered; oracle lines={lines}")

        # Stop the oracle (recorded PID) before testing unplug/replug: accepting
        # RESTARTBRL makes brltty defer its driver restart.
        try:
            oracle.terminate()
            oracle.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            oracle.kill()
            oracle.wait(timeout=1.0)
        oracle = None
        time.sleep(0.05)

        t_unplug = peer.unplug()
        _expect(peer.wait_disconnected(timeout=1.0), "peer disconnect event")
        time.sleep(0.25)
        replug_elapsed = peer.replug(timeout=2.0)
        restored = peer.wait_for_frame(after_seq=seq_before, timeout=2.0)
        reconnect_s = time.monotonic() - t_unplug
        _expect(restored is not None, "no Braille frame after replug")
        _expect(reconnect_s <= 2.0, f"unplug/replug reconnect took {reconnect_s:.3f}s > 2s")
        metrics["vr_replug_s"] = round(replug_elapsed, 3)
        metrics["vr_unplug_to_frame_s"] = round(reconnect_s, 3)

        # brltty restart: kill the recorded brltty PID, start a new instance.
        old_pid = launcher.pid
        _expect(old_pid is not None, "launcher pid")
        seq_before_restart = peer.frame_count()
        t_kill = launcher.kill()
        _expect(peer.wait_disconnected(timeout=1.5), "peer did not observe brltty EOF")
        seq_before_restart = peer.frame_count()
        launcher.start()
        _expect(launcher.pid != old_pid, "new brltty PID")
        peer.replug(timeout=2.0)
        restored = peer.wait_for_frame(after_seq=seq_before_restart, timeout=2.0)
        restart_s = time.monotonic() - t_kill
        _expect(restored is not None, "no Braille frame after brltty restart")
        _expect(restart_s <= 2.0, f"brltty restart reconnect took {restart_s:.3f}s > 2s")
        metrics["vr_restart_s"] = round(restart_s, 3)
        return "private brltty + vr peer + oracle: write, route/keys, replug, restart", metrics
    finally:
        if oracle is not None:
            try:
                oracle.terminate()
                oracle.wait(timeout=1.0)
            except (OSError, subprocess.TimeoutExpired):
                try:
                    oracle.kill()
                except OSError:
                    pass
        peer.close()
        launcher.stop(force=True)


def run_selftests(root: str) -> list[Result]:
    results: list[Result] = []
    pure_tests = [
        ("proto_frames", _test_proto_frames),
        ("proto_decode", _test_proto_decode),
        ("vr_protocol", _test_vr_protocol),
    ]
    for name, fn in pure_tests:
        start = time.monotonic()
        try:
            detail = fn()
            results.append(Result(f"selftest/{name}", "PASS", detail, duration=time.monotonic() - start))
        except Exception as exc:  # noqa: BLE001 - report any failure
            results.append(
                Result(f"selftest/{name}", "FAIL", f"{type(exc).__name__}: {exc}", duration=time.monotonic() - start)
            )

    start = time.monotonic()
    try:
        detail = _test_helper_lookup(root)
        results.append(Result("selftest/helper_lookup", "PASS", detail, duration=time.monotonic() - start))
    except Exception as exc:  # noqa: BLE001
        results.append(
            Result("selftest/helper_lookup", "FAIL", f"{type(exc).__name__}: {exc}", duration=time.monotonic() - start)
        )

    start = time.monotonic()
    if os.environ.get("GORCA_BRAILLE_NS") != "1":
        results.append(
            Result(
                "selftest/environment",
                "SKIP",
                "requires private namespace (run through run.sh / bin/braille-ns.sh)",
            )
        )
    elif not shutil.which("brltty"):
        results.append(Result("selftest/environment", "SKIP", "brltty not installed"))
    elif which_python_with_brlapi() is None:
        results.append(
            Result("selftest/environment", "SKIP", "system python3-brlapi module not available")
        )
    else:
        try:
            detail, metrics = _test_environment(root)
            results.append(
                Result(
                    "selftest/environment",
                    "PASS",
                    detail,
                    metrics=metrics,
                    duration=time.monotonic() - start,
                )
            )
        except Exception as exc:  # noqa: BLE001
            results.append(
                Result(
                    "selftest/environment",
                    "FAIL",
                    f"{type(exc).__name__}: {exc}",
                    duration=time.monotonic() - start,
                )
            )
    return results
