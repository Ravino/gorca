"""End-to-end scenarios for the braille helper harness (ADR-0009 section 14.4).

Each scenario runs against a fresh private brltty + virtual vr display peer in
the private namespace.  Driver-rendering details (golden cells, layout) are
asserted only on simple deterministic `en-us-g1` / `ru-litbrl` inputs so the
scenarios stay focused on the helper boundary: connect, write/Shown, routing,
display keys, resize, unplug/replug, brltty restart, helper kill/SIGSTOP and
malformed protocol input.
"""

from __future__ import annotations

import os
import signal
import struct
import time
from typing import Any, Callable

import braille_proto as proto
from brltty_launcher import BrlttyLauncher
from common import Result, make_run_dir
from helper_client import HelperClient
from vr_peer import VrPeer

# Golden liblouis 3.33 cells for deterministic simple inputs (dot masks).
ABC = [0x01, 0x03, 0x09]
HELLO = [0x13, 0x11, 0x07, 0x07, 0x15]
XYZ = [0x2D, 0x3D, 0x35]
PRIVET = [0x0F, 0x17, 0x0A, 0x3A, 0x11, 0x1E]


class ScenarioFailure(AssertionError):
    pass


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise ScenarioFailure(message)


def pad(cells: list[int], cols: int = 20, rows: int = 1) -> list[int]:
    out = list(cells)[: cols * rows]
    out.extend([0] * (cols * rows - len(out)))
    return out


def show_presentation(
    *,
    id: int = 1,
    epoch: int = 1,
    text: str = "abc",
    ui_lang: str = "en",
    lang: str | None = None,
    style: str = "literary",
    spans: list[dict[str, Any]] | None = None,
    kind: str = "focus",
    cursor: tuple[int, int] | None = None,
    withheld: bool = False,
) -> dict[str, Any]:
    region = proto.make_region(
        text,
        lang=lang if lang is not None else ui_lang,
        style=style,
        spans=spans or [],
    )
    return proto.make_presentation(
        id=id,
        epoch=epoch,
        kind=kind,
        ui_lang=ui_lang,
        regions=[region],
        cursor=cursor,
        withheld=withheld,
    )


class ScenarioEnv:
    """One private display (brltty + vr peer) plus recorded helper clients."""

    def __init__(self, root: str, name: str, helper_binary: str) -> None:
        self.dir = make_run_dir(root, name)
        self.helper_binary = helper_binary
        self.launcher = BrlttyLauncher(self.dir)
        self.peer = VrPeer(self.launcher.socket_path, cols=20, rows=1)
        self.helpers: list[HelperClient] = []
        self._display_started = False

    def start_display(self, cols: int = 20, rows: int = 1) -> None:
        self.launcher.start()
        self.peer.cols = cols
        self.peer.rows = rows
        self.peer.connect()
        frame = self.peer.wait_for_frame(
            timeout=2.0, predicate=lambda f: len(f.cells) == cols * rows
        )
        expect(frame is not None, "brltty did not accept initial display dimensions")
        self._display_started = True

    def new_helper(self, env: dict[str, str] | None = None) -> HelperClient:
        helper = HelperClient(self.helper_binary, self.dir, env=env)
        self.helpers.append(helper)
        return helper

    def start_helper(
        self,
        *,
        config: dict[str, Any] | None = None,
        presentation: dict[str, Any] | None = None,
        ready_timeout: float = 2.0,
        shown_timeout: float = 1.5,
    ) -> tuple[HelperClient, proto.LinkWire, proto.HelperEvent | None]:
        helper = self.new_helper()
        helper.start()
        link, shown = helper.setup(
            config=config,
            presentation=presentation,
            ready_timeout=ready_timeout,
            shown_timeout=shown_timeout,
        )
        return helper, link, shown

    def wait_ready_dims(
        self,
        helper: HelperClient,
        cols: int,
        rows: int,
        *,
        timeout: float = 2.0,
        since: int = 0,
    ) -> tuple[proto.HelperEvent, proto.LinkWire] | None:
        def matches(msg: proto.HelperMsg) -> bool:
            return (
                isinstance(msg, proto.StateMsg)
                and msg.link.kind == "ready"
                and msg.link.cols == cols
                and msg.link.rows == rows
            )

        event = helper.wait_for(matches, timeout=timeout, since=since)
        if event is None:
            return None
        assert isinstance(event.msg, proto.StateMsg)
        return event, event.msg.link

    def helper_hello(self, helper: HelperClient) -> proto.HelperHello | None:
        for event in helper.events:
            if isinstance(event.msg, proto.HelperHello):
                return event.msg
        return None

    def close(self) -> None:
        for helper in self.helpers:
            try:
                helper.close(timeout=0.3)
            except Exception:  # noqa: BLE001 - teardown must not mask failures
                pass
        try:
            self.peer.close()
        except Exception:  # noqa: BLE001
            pass
        try:
            self.launcher.stop(force=True, timeout=0.5)
        except Exception:  # noqa: BLE001
            pass


def _assert_no_helper_errors(helper: HelperClient) -> None:
    expect(not helper.errors, f"helper protocol errors: {helper.errors}")
    errors = [e.msg for e in helper.events if isinstance(e.msg, proto.ErrorMsg)]
    expect(not errors, f"helper sent Error: {errors}")


# -- scenarios -----------------------------------------------------------------


def scenario_connect(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, shown = env.start_helper(
        config=proto.make_config(),
        presentation=show_presentation(id=1, epoch=1, text="abc"),
    )
    expect(link.kind == "ready", f"expected Ready, got {link}")
    expect(link.cols == 20 and link.rows == 1, f"display dims {link.cols}x{link.rows}")
    expect(link.cell_dots == 8, f"cell_dots {link.cell_dots}")
    expect(link.driver == "vr", f"driver {link.driver!r}")
    hello = env.helper_hello(helper)
    expect(hello is not None, "helper Hello missing")
    expect(hello is not None and hello.version == proto.PROTO_VERSION, f"Hello version {hello}")
    expect(hello is not None and hello.brlapi is not None, f"Hello brlapi version {hello}")
    expect(hello is not None and hello.louis is not None, f"Hello louis version {hello}")
    expect(shown is not None, "Shown missing")
    assert shown is not None and isinstance(shown.msg, proto.ShownMsg)
    expect(shown.msg.id == 1 and shown.msg.epoch == 1, f"Shown id/epoch {shown.msg}")
    expect(shown.msg.cells == 20, f"Shown cells {shown.msg.cells}")
    frame = env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0)
    expect(frame is not None, f"dots not received; last={env.peer.snapshot()['last_cells']}")
    _assert_no_helper_errors(helper)
    return (
        f"Ready {link.cols}x{link.rows}/{link.driver} cell_dots={link.cell_dots}; "
        f"Shown id=1 cells=20; dots matched",
        {"brlapi": hello.brlapi if hello else "", "louis": hello.louis if hello else ""},
    )


def scenario_write(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, _ = env.start_helper(presentation=show_presentation(id=1, epoch=1, text="abc"))
    expect(link.kind == "ready", f"not Ready: {link}")
    frame1 = env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0)
    expect(frame1 is not None, "abc frame missing")

    seq = env.peer.frame_count()
    mark = helper.event_count()
    helper.send_show(show_presentation(id=2, epoch=2, text="hello"))
    shown2 = helper.wait_shown(id=2, timeout=1.5, since=mark)
    expect(shown2 is not None, "Shown id=2 missing")
    assert shown2 is not None and isinstance(shown2.msg, proto.ShownMsg)
    expect(shown2.msg.cells == 20, f"Shown cells {shown2.msg.cells}")
    frame2 = env.peer.wait_for_dots(expected=pad(HELLO, 20), timeout=2.0, after_seq=seq)
    expect(frame2 is not None, "hello frame missing")

    seq = env.peer.frame_count()
    mark = helper.event_count()
    helper.send_show(show_presentation(id=3, epoch=3, text="xyz"))
    shown3 = helper.wait_shown(id=3, timeout=1.5, since=mark)
    expect(shown3 is not None, "Shown id=3 missing")
    frame3 = env.peer.wait_for_dots(expected=pad(XYZ, 20), timeout=2.0, after_seq=seq)
    expect(frame3 is not None, "xyz frame missing")

    # Russian literary table through the same helper/liblouis instance.
    seq = env.peer.frame_count()
    mark = helper.event_count()
    helper.send_show(
        show_presentation(id=4, epoch=4, text="Привет", ui_lang="ru", lang="ru", style="literary")
    )
    shown4 = helper.wait_shown(id=4, timeout=1.5, since=mark)
    expect(shown4 is not None, "Shown id=4 missing")
    frame4 = env.peer.wait_for_dots(expected=pad(PRIVET, 20), timeout=2.0, after_seq=seq)
    expect(frame4 is not None, "ru frame missing")
    _assert_no_helper_errors(helper)
    return (
        "four Show/Shown frames (abc, hello, xyz, Привет) matched exact cells",
        {"frames": env.peer.frame_count()},
    )


def scenario_routing(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    node = (3, 9, 42)
    doc = 7
    spans = [
        proto.make_span((0, 5), {"kind": "linear", "node": node}, base=100),
        proto.make_span((5, 8), {"kind": "browse", "doc": doc}, base=20),
        proto.make_span((8, 10), {"kind": "review_line", "line": 4}, base=0),
    ]
    helper, link, shown = env.start_helper(
        config=proto.make_config(routing_keys=True),
        presentation=show_presentation(id=7, epoch=3, text="abcdefghij", spans=spans),
    )
    expect(link.kind == "ready", f"not Ready: {link}")
    expect(shown is not None, "Shown missing")

    def route(cell_1based: int, timeout: float = 1.0) -> proto.RouteMsg | None:
        mark = helper.event_count()
        env.peer.inject_route(cell_1based)
        event = helper.wait_route(present=7, timeout=timeout, since=mark)
        if event is None:
            return None
        assert isinstance(event.msg, proto.RouteMsg)
        return event.msg

    msg = route(3)
    expect(
        msg is not None
        and msg.hit == proto.RouteHit(kind="caret", node=node, offset=102),
        f"Route cell 3 (1-based) -> {msg}",
    )
    msg = route(1)
    expect(
        msg is not None
        and msg.hit == proto.RouteHit(kind="caret", node=node, offset=100),
        f"Route cell 1 -> {msg}",
    )
    msg = route(6)
    expect(
        msg is not None and msg.hit == proto.RouteHit(kind="browse", doc=doc, offset=20),
        f"Route cell 6 -> {msg}",
    )
    msg = route(9)
    expect(
        msg is not None
        and msg.hit == proto.RouteHit(kind="review", line=4, offset=0),
        f"Route cell 9 -> {msg}",
    )
    msg = route(10)
    expect(
        msg is not None
        and msg.hit == proto.RouteHit(kind="review", line=4, offset=1),
        f"Route cell 10 -> {msg}",
    )
    # Cell 11 (0-based 10) is past the mapped text: either no event or None.
    padding = route(11, timeout=0.4)
    expect(
        padding is None or padding.hit.kind == "none",
        f"padding cell routed unexpectedly: {padding}",
    )

    # routing_keys=false must ignore ROUTE at BrlAPI.
    mark = helper.event_count()
    helper.send_configure(proto.make_config(routing_keys=False))
    helper.send_ping()
    expect(helper.wait_pong(timeout=1.0, since=mark) is not None, "Pong after Configure")
    time.sleep(0.15)
    mark = helper.event_count()
    env.peer.inject_route(3)
    ignored = helper.wait_route(present=7, timeout=0.35, since=mark)
    expect(ignored is None, f"routing_keys=false still emitted Route: {ignored}")

    # Re-enable routing live and verify it works again.
    mark = helper.event_count()
    helper.send_configure(proto.make_config(routing_keys=True))
    helper.send_ping()
    expect(helper.wait_pong(timeout=1.0, since=mark) is not None, "Pong after re-enable")
    time.sleep(0.15)
    msg = route(3)
    expect(
        msg is not None
        and msg.hit == proto.RouteHit(kind="caret", node=node, offset=102),
        f"Route after re-enable -> {msg}",
    )

    # Withheld presentation must not expose routes.
    mark = helper.event_count()
    seq = env.peer.frame_count()
    helper.send_show(
        show_presentation(
            id=8,
            epoch=4,
            text="abcdefghij",
            spans=spans,
            kind="prompt",
            withheld=True,
        )
    )
    expect(helper.wait_shown(id=8, timeout=1.5, since=mark) is not None, "withheld Shown")
    env.peer.wait_for_frame(timeout=1.5, after_seq=seq)
    mark = helper.event_count()
    env.peer.inject_route(3)
    withheld_event = helper.wait_route(timeout=0.4, since=mark)
    expect(
        withheld_event is None
        or (
            isinstance(withheld_event.msg, proto.RouteMsg)
            and withheld_event.msg.hit.kind == "none"
        ),
        f"withheld presentation routed: {withheld_event}",
    )
    _assert_no_helper_errors(helper)
    return (
        "caret/browse/review routing with 0-based cell mapping; routing_keys=false ignores; "
        "withheld has no route",
        {},
    )


def scenario_display_keys(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, shown = env.start_helper(
        config=proto.make_config(extended_keys=True, routing_keys=True),
        presentation=show_presentation(id=1, epoch=1, text="abc"),
    )
    expect(link.kind == "ready", f"not Ready: {link}")
    expect(shown is not None, "Shown missing")

    basic = [
        ("LnUp", "line_up"),
        ("LnDn", "line_down"),
        ("WinUp", "win_up"),
        ("WinDn", "win_down"),
        ("Top", "top"),
        ("Bot", "bottom"),
        ("LnBeg", "line_start"),
        ("LnEnd", "line_end"),
        ("Home", "home"),
        ("Back", "back"),
        ("Refresh", "refresh"),
        ("FWINLT", "pan_left"),
        ("FWINRT", "pan_right"),
        ("HWINLT", "pan_left_half"),
        ("HWINRT", "pan_right_half"),
        ("CHRLT", "cell_left"),
        ("CHRRT", "cell_right"),
    ]
    last_at = -1
    for token, expected in basic:
        mark = helper.event_count()
        env.peer.inject_basic(token)
        event = helper.wait_key(expected, timeout=1.0, since=mark)
        expect(event is not None, f"key {token} -> {expected} not delivered")
        assert event is not None and isinstance(event.msg, proto.KeyMsg)
        expect(event.msg.at_ms >= last_at, f"at_ms went backwards: {event.msg}")
        last_at = event.msg.at_ms

    # brltty 6.7's vr driver maps `KEY_FUNCTION n` to X11 keysym
    # 0xFFBE + n (i.e. XK_F(n+1)); XK_F1 itself is not emitted by the virtual
    # driver, and KEY_FUNCTION 12/13 yield F13/F14, which the helper counts
    # and drops as out-of-range.  Reachable canonical keys are fn2..fn12.
    extended = [(f"KEY_FUNCTION {n}", f"fn{n + 1}") for n in range(1, 12)] + [
        ("PREFMENU", "pref_menu"),
        ("INFO", "info"),
        ("HELP", "help"),
    ]
    for token, expected in extended:
        mark = helper.event_count()
        env.peer.inject(token)
        event = helper.wait_key(expected, timeout=1.0, since=mark)
        expect(event is not None, f"extended key {token} -> {expected} not delivered")
        assert event is not None and isinstance(event.msg, proto.KeyMsg)
        expect(event.msg.at_ms >= last_at, f"at_ms went backwards: {event.msg}")
        last_at = event.msg.at_ms

    # Out-of-range function keys (F13/F14) and unbound keys are dropped.
    for token in ("KEY_FUNCTION 12", "KEY_FUNCTION 13", "KEY_ENTER"):
        mark = helper.event_count()
        env.peer.inject(token)
        time.sleep(0.25)
        unexpected = [
            e.msg
            for e in helper.events[mark:]
            if isinstance(e.msg, proto.KeyMsg)
        ]
        expect(not unexpected, f"unbound extended key {token} produced {unexpected}")

    # extended_keys=false: bind extended keys back to brltty, keep basic working.
    mark = helper.event_count()
    helper.send_configure(
        proto.make_config(extended_keys=False, routing_keys=True)
    )
    helper.send_ping()
    expect(helper.wait_pong(timeout=1.0, since=mark) is not None, "Pong after Configure")
    time.sleep(0.15)
    mark = helper.event_count()
    env.peer.inject("KEY_FUNCTION 3")
    time.sleep(0.3)
    unexpected = [
        e.msg for e in helper.events[mark:] if isinstance(e.msg, proto.KeyMsg)
    ]
    expect(
        not any(isinstance(m, proto.KeyMsg) and m.key.startswith("fn") for m in unexpected),
        f"extended_keys=false forwarded function key: {unexpected}",
    )
    mark = helper.event_count()
    env.peer.inject_basic("LnDn")
    expect(
        helper.wait_key("line_down", timeout=1.0, since=mark) is not None,
        "basic key stopped working with extended_keys=false",
    )
    _assert_no_helper_errors(helper)
    return (
        f"{len(basic)} basic + {len(extended)} extended keys normalized; unbound dropped; "
        f"extended_keys=false ignores function keys",
        {"basic_keys": len(basic), "extended_keys": len(extended)},
    )


def scenario_resize(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, _ = env.start_helper(presentation=show_presentation(id=1, epoch=1, text="abc"))
    expect(link.kind == "ready", f"not Ready: {link}")
    expect(env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0) is not None, "initial frame")

    mark = helper.event_count()
    seq = env.peer.frame_count()
    env.peer.resize(12, 2)
    ready = env.wait_ready_dims(helper, 12, 2, timeout=1.5, since=mark)
    expect(ready is not None, "no Ready(12x2) after resize")
    frame = env.peer.wait_for_frame(
        timeout=2.0,
        after_seq=seq,
        predicate=lambda f: len(f.cells) == 24 and list(f.cells[:3]) == ABC,
    )
    expect(frame is not None, "no 24-cell frame after resize to 12x2")
    assert frame is not None
    expect(list(frame.cells[3:]) == [0] * 21, "12x2 frame padding not blank")

    mark = helper.event_count()
    seq = env.peer.frame_count()
    env.peer.resize(10, 1)
    ready2 = env.wait_ready_dims(helper, 10, 1, timeout=1.5, since=mark)
    expect(ready2 is not None, "no Ready(10x1) after resize")
    frame2 = env.peer.wait_for_dots(expected=pad(ABC, 10), timeout=2.0, after_seq=seq)
    expect(frame2 is not None, "no 10-cell frame after resize to 10x1")
    _assert_no_helper_errors(helper)
    return (
        "resize 20x1 -> 12x2 -> 10x1: Ready dims updated and frames re-laid out",
        {"frames": env.peer.frame_count()},
    )


def scenario_unplug_replug(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, _ = env.start_helper(
        config=proto.make_config(extended_keys=False),
        presentation=show_presentation(id=1, epoch=1, text="abc"),
    )
    expect(link.kind == "ready", f"not Ready: {link}")
    baseline = env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0)
    expect(baseline is not None, "baseline frame missing")
    seq = env.peer.frame_count()
    mark = helper.event_count()

    t_unplug = env.peer.unplug()
    lost = helper.wait_state(("lost", "disconnected"), timeout=1.5, since=mark)
    expect(lost is not None, "helper did not report Lost/Disconnected after unplug")
    sleep_for = max(0.0, 0.4 - (time.monotonic() - t_unplug))
    if sleep_for > 0:
        time.sleep(sleep_for)

    mark = helper.event_count()
    t_replug_start = time.monotonic()
    connect_s = env.peer.replug(timeout=2.0)
    ready = env.wait_ready_dims(helper, 20, 1, timeout=2.0, since=mark)
    expect(ready is not None, "helper not Ready(20x1) after replug")
    # brltty's vr driver suppresses unchanged `Braille` lines, so the cached
    # abc frame brltty sends on peer connect cannot prove the helper redrew.
    # A Shown ack for the cached presentation proves the helper's writeDots
    # after Ready; a changed Show below proves the frame path end to end.
    shown = helper.wait_shown(id=1, timeout=1.5, since=mark)
    expect(shown is not None, "helper did not redraw cached presentation (no Shown) after replug")
    assert shown is not None and isinstance(shown.msg, proto.ShownMsg)
    expect(shown.msg.epoch == 1 and shown.msg.cells == 20, f"redraw Shown {shown.msg}")
    restored_s = shown.ts - t_replug_start
    total_s = shown.ts - t_unplug
    expect(restored_s <= 2.0, f"reconnect after replug took {restored_s:.3f}s > 2s")
    expect(total_s <= 2.0, f"unplug->redraw took {total_s:.3f}s > 2s")

    # After reconnect, a changed presentation must reach the vr peer.
    seq2 = env.peer.frame_count()
    mark2 = helper.event_count()
    helper.send_show(show_presentation(id=2, epoch=2, text="xyz"))
    expect(helper.wait_shown(id=2, timeout=1.5, since=mark2) is not None, "Shown id=2 after replug")
    frame = env.peer.wait_for_dots(expected=pad(XYZ, 20), timeout=2.0, after_seq=seq2)
    expect(frame is not None, "changed dots not delivered after replug")
    expect(helper.is_alive(), "helper exited during unplug/replug")
    expect(env.launcher.is_alive(), "brltty exited during unplug/replug")
    _assert_no_helper_errors(helper)
    return (
        f"Lost->replug->Ready+redraw Shown in {restored_s:.3f}s "
        f"(unplug-to-redraw {total_s:.3f}s); changed Show frame matched",
        {
            "reconnect_s": round(restored_s, 3),
            "unplug_to_redraw_s": round(total_s, 3),
            "peer_connect_s": round(connect_s, 3),
            "helper_ready_ms": round((ready[0].ts - t_replug_start) * 1000, 1),
            "helper_redraw_ms": round(restored_s * 1000, 1),
        },
    )


def scenario_brltty_restart(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, _ = env.start_helper(
        config=proto.make_config(extended_keys=False),
        presentation=show_presentation(id=1, epoch=1, text="abc"),
    )
    expect(link.kind == "ready", f"not Ready: {link}")
    baseline = env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0)
    expect(baseline is not None, "baseline frame missing")
    seq = env.peer.frame_count()
    mark = helper.event_count()
    old_pid = env.launcher.pid
    expect(old_pid is not None, "launcher has no pid")

    t_kill = env.launcher.kill()
    lost = helper.wait_state(("lost", "disconnected"), timeout=1.5, since=mark)
    expect(lost is not None, "helper did not report Lost/Disconnected after brltty kill")
    expect(env.peer.wait_disconnected(timeout=1.5), "vr peer did not see brltty EOF")

    env.launcher.start()
    expect(env.launcher.pid != old_pid, "brltty PID did not change on restart")
    t_restart = time.monotonic()
    connect_s = env.peer.replug(timeout=2.0)
    # Helper may briefly report Ready with stale/1x1 dims if it raced the display
    # reconnect; it must settle on the 20x1 display (search events since the kill,
    # never the pre-restart Ready event).
    ready = env.wait_ready_dims(helper, 20, 1, timeout=2.0, since=mark)
    expect(ready is not None, "helper not Ready(20x1) after brltty restart")
    shown = helper.wait_shown(id=1, timeout=1.5, since=mark)
    expect(shown is not None, "helper did not redraw cached presentation (no Shown) after restart")
    assert shown is not None and isinstance(shown.msg, proto.ShownMsg)
    expect(shown.msg.epoch == 1 and shown.msg.cells == 20, f"redraw Shown {shown.msg}")
    frame = env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0, after_seq=seq)
    expect(frame is not None, "dots not restored after brltty restart")
    assert frame is not None
    total_s = frame.timestamp - t_kill
    redraw_s = shown.ts - t_kill
    expect(max(total_s, redraw_s) <= 2.0,
           f"brltty restart reconnect took {max(total_s, redraw_s):.3f}s > 2s")
    expect(helper.is_alive(), "helper exited during brltty restart")
    _assert_no_helper_errors(helper)
    return (
        f"brltty killed/restarted (pid {old_pid}->{env.launcher.pid}); "
        f"Ready+redraw+dots in {max(total_s, redraw_s):.3f}s "
        f"(restart-to-frame {total_s:.3f}s)",
        {
            "restart_to_dots_s": round(total_s, 3),
            "restart_to_redraw_s": round(redraw_s, 3),
            "brltty_restart_to_ready_s": round((t_restart - t_kill), 3),
            "peer_replug_s": round(connect_s, 3),
            "old_pid": old_pid,
            "new_pid": env.launcher.pid,
        },
    )


def scenario_helper_kill(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    helper, link, _ = env.start_helper(
        config=proto.make_config(extended_keys=False),
        presentation=show_presentation(id=1, epoch=1, text="abc"),
    )
    expect(link.kind == "ready", f"not Ready: {link}")
    baseline = env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0)
    expect(baseline is not None, "baseline frame missing")
    old_pid = helper.pid
    expect(old_pid is not None, "helper pid missing")
    seq = env.peer.frame_count()

    helper.signal(signal.SIGKILL)
    expect(helper.wait_exit(timeout=1.0) is not None, "killed helper did not exit")
    expect(not helper.is_alive(), "helper still alive after SIGKILL")
    helper.close(timeout=0.2)
    expect(env.peer.connected, "vr peer lost connection when helper was killed")
    expect(env.launcher.is_alive(), "brltty exited when helper was killed")

    t_spawn = time.monotonic()
    replacement = env.new_helper()
    replacement.start()
    expect(replacement.pid != old_pid, "replacement helper reused PID")
    hello = replacement.handshake(timeout=1.0)
    hello_ms = (hello.ts - t_spawn) * 1000.0
    replacement.send_configure(proto.make_config(extended_keys=False))
    ready = replacement.wait_ready(timeout=2.0)
    expect(ready is not None, "replacement helper not Ready")
    # Send changed content (xyz): brltty already holds abc on the still-connected
    # vr peer and does not emit an unchanged Braille line.
    mark = replacement.event_count()
    replacement.send_show(show_presentation(id=2, epoch=2, text="xyz"))
    shown = replacement.wait_shown(id=2, timeout=1.5, since=mark)
    expect(shown is not None, "replacement helper did not write presentation")
    frame = env.peer.wait_for_dots(expected=pad(XYZ, 20), timeout=2.0, after_seq=seq)
    expect(frame is not None, "changed dots not delivered after helper kill/restart")
    assert frame is not None
    restore_s = frame.timestamp - t_spawn
    expect(restore_s <= 2.0, f"helper kill restore took {restore_s:.3f}s > 2s")

    # SIGSTOP/SIGCONT: the helper process may pause but must resume cleanly.
    replacement.signal(signal.SIGSTOP)
    time.sleep(0.15)
    replacement.signal(signal.SIGCONT)
    seq = env.peer.frame_count()
    mark = replacement.event_count()
    replacement.send_show(show_presentation(id=3, epoch=3, text="hello"))
    expect(replacement.wait_shown(id=3, timeout=1.5, since=mark) is not None, "Shown after SIGCONT")
    frame2 = env.peer.wait_for_dots(expected=pad(HELLO, 20), timeout=2.0, after_seq=seq)
    expect(frame2 is not None, "dots not updated after SIGCONT")
    _assert_no_helper_errors(replacement)
    return (
        f"SIGKILL helper -> replacement Ready+Shown+new dots in {restore_s:.3f}s; "
        f"SIGSTOP/SIGCONT resumed",
        {
            "restore_s": round(restore_s, 3),
            "hello_ms": round(hello_ms, 1),
            "old_pid": old_pid,
            "new_pid": replacement.pid,
        },
    )


def _raw_config_bad_enum() -> bytes:
    payload = (
        b"\x01"
        + struct.pack("<H", 0)
        + struct.pack("<H", 0)
        + bytes([9, 0, 0, 0, 1, 0])
        + struct.pack("<H", 2)
        + b"en"
    )
    return proto.frame(proto.TAG_CLIENT_CONFIGURE, payload)


def _raw_show_bad_region_count() -> bytes:
    payload = (
        struct.pack("<QQB", 1, 1, 0)
        + struct.pack("<H", 2)
        + b"en"
        + b"\x00\x00\x00\x00"  # withheld, flash, no cursor, no selection
        + bytes([9])  # > MAX_REGIONS
    )
    return proto.frame(proto.TAG_CLIENT_SHOW, payload)


def _raw_show_bad_utf8() -> bytes:
    payload = (
        struct.pack("<QQB", 1, 1, 0)
        + struct.pack("<H", 2)
        + b"\xff\xfe"
        + b"\x00\x00\x00\x00\x00"
    )
    return proto.frame(proto.TAG_CLIENT_SHOW, payload)


def _raw_show_bad_span() -> bytes:
    # One region "abc" (3 scalars) with a span 0..99 (out of range).
    payload = bytearray()
    payload += struct.pack("<QQB", 1, 1, 0)
    payload += struct.pack("<H", 2) + b"en"
    payload += b"\x00\x00\x00\x00"  # withheld, flash, cursor off, selection off
    payload += b"\x01"  # one region
    payload += struct.pack("<H", 3) + b"abc"
    payload += b"\x00"  # no lang
    payload += bytes([1, 0])  # literary, space
    payload += struct.pack("<H", 1)  # one span
    payload += struct.pack("<II", 0, 99)
    payload += b"\x00"  # dest none
    payload += struct.pack("<I", 0)
    return proto.frame(proto.TAG_CLIENT_SHOW, bytes(payload))


def _raw_show_truncated_string() -> bytes:
    payload = (
        struct.pack("<QQB", 1, 1, 0)
        + struct.pack("<H", 2)
        + b"en"
        + b"\x00\x00\x00\x00"
        + b"\x01"
        + struct.pack("<H", 0xFFFF)
        + b"abc"
    )
    return proto.frame(proto.TAG_CLIENT_SHOW, payload)


def _rss_kib(pid: int) -> int | None:
    try:
        with open(f"/proc/{pid}/status", "r", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        return None
    return None


def scenario_malformed_input(env: ScenarioEnv) -> tuple[str, dict[str, Any]]:
    env.start_display(cols=20, rows=1)
    cases: list[tuple[str, bytes, bool]] = [
        ("truncated_header", b"\x01\x00", True),
        ("oversized_length", struct.pack("<I", proto.MAX_FRAME_LEN + 1) + b"\x05" + b"x" * 8, True),
        ("unknown_tag", proto.frame(0x7F, b""), True),
        ("bad_config_enum", _raw_config_bad_enum(), True),
        ("too_many_regions", _raw_show_bad_region_count(), True),
        ("bad_utf8_lang", _raw_show_bad_utf8(), True),
        ("bad_route_span", _raw_show_bad_span(), True),
        ("truncated_string", _raw_show_truncated_string(), True),
        ("garbage_length", b"\xff" * 64, True),
        ("zero_length_unknown_tag", proto.frame(0x00, b""), True),
    ]
    summary: list[str] = []
    max_rss_delta = 0
    for name, payload, close_stdin in cases:
        helper = env.new_helper()
        helper.start()
        try:
            helper.handshake(timeout=1.0)
            baseline_rss = _rss_kib(helper.pid) if helper.pid else None
            helper.send_raw(payload)
            if close_stdin and helper.proc is not None and helper.proc.stdin is not None:
                try:
                    helper.proc.stdin.close()
                except OSError:
                    pass
            mark = helper.event_count()
            deadline = time.monotonic() + 1.0
            produced_error = False
            exited = False
            while time.monotonic() < deadline:
                if helper.wait_error(timeout=0.05, since=mark) is not None:
                    produced_error = True
                if helper.proc is not None and helper.proc.poll() is not None:
                    exited = True
                    helper.exit_code = helper.proc.returncode
                    break
            if helper.is_alive() and helper.pid is not None:
                now_rss = _rss_kib(helper.pid)
                if baseline_rss is not None and now_rss is not None:
                    delta = max(0, now_rss - baseline_rss)
                    max_rss_delta = max(max_rss_delta, delta)
                    expect(
                        delta < 64 * 1024,
                        f"{name}: RSS grew by {delta} KiB (unbounded allocation?)",
                    )
            expect(
                produced_error or exited,
                f"{name}: malformed frame neither produced Error nor closed the helper "
                f"(alive={helper.is_alive()}, stderr={helper.stderr_text()!r})",
            )
            stderr = helper.stderr_text()
            expect("panicked" not in stderr, f"{name}: helper panicked: {stderr[-300:]}")
            if exited:
                expect(
                    helper.exit_code is not None and helper.exit_code >= 0,
                    f"{name}: helper died by signal (status {helper.exit_code})",
                )
            expect(not helper.errors, f"{name}: helper framing errors: {helper.errors}")
            summary.append(
                f"{name}={'error' if produced_error else 'closed'}"
            )
        finally:
            helper.close(timeout=0.3)
    # A fresh helper still works after all malformed inputs.
    helper, link, shown = env.start_helper(
        config=proto.make_config(), presentation=show_presentation(id=1, epoch=1, text="abc")
    )
    expect(link.kind == "ready", f"post-malformed helper not Ready: {link}")
    expect(shown is not None, "post-malformed helper Shown missing")
    expect(
        env.peer.wait_for_dots(expected=pad(ABC, 20), timeout=2.0) is not None,
        "post-malformed helper did not write dots",
    )
    _assert_no_helper_errors(helper)
    return (
        f"{len(cases)} malformed inputs rejected without panic/unbounded allocation; "
        f"fresh helper healthy",
        {"cases": len(cases), "max_rss_delta_kib": max_rss_delta},
    )


SCENARIOS: list[tuple[str, Callable[[ScenarioEnv], tuple[str, dict[str, Any]]]]] = [
    ("connect", scenario_connect),
    ("write", scenario_write),
    ("routing", scenario_routing),
    ("display_keys", scenario_display_keys),
    ("resize", scenario_resize),
    ("unplug_replug", scenario_unplug_replug),
    ("brltty_restart", scenario_brltty_restart),
    ("helper_kill", scenario_helper_kill),
    ("malformed_input", scenario_malformed_input),
]


def run_scenario(
    name: str,
    fn: Callable[[ScenarioEnv], tuple[str, dict[str, Any]]],
    root: str,
    helper_binary: str,
) -> Result:
    start = time.monotonic()
    env = ScenarioEnv(root, name, helper_binary)
    try:
        detail, metrics = fn(env)
        return Result(
            f"scenario/{name}",
            "PASS",
            detail,
            metrics=metrics,
            duration=time.monotonic() - start,
            log_dir=env.dir,
        )
    except Exception as exc:  # noqa: BLE001 - report any failure with context
        log_tail = ""
        if env.launcher is not None:
            tail = env.launcher.log_tail(12)
            if tail:
                log_tail = f"; brltty log tail: {tail.splitlines()[-3:]}"
        helper_stderr = ""
        helper_states = ""
        for helper in env.helpers:
            text = helper.stderr_text().strip()
            if text and not helper_stderr:
                helper_stderr = f"; helper stderr: {text[-300:]}"
            states = [e.msg.link for e in helper.events if isinstance(e.msg, proto.StateMsg)]
            if states and not helper_states:
                tail = [
                    f"{link.kind}({link.reason})" if link.reason else link.kind
                    for link in states[-5:]
                ]
                helper_states = f"; helper states: {' -> '.join(tail)}"
        return Result(
            f"scenario/{name}",
            "FAIL",
            f"{type(exc).__name__}: {exc}{helper_states}{log_tail}{helper_stderr}",
            duration=time.monotonic() - start,
            log_dir=env.dir,
        )
    finally:
        env.close()
