"""Helper-boundary performance scenarios (B1/B2/B3, ADR-0009 section 14.5).

Runs inside the private namespace (bin/braille-ns.sh): one private brltty
with the virtual `vr` driver, one virtual display peer and the real
`gorca-braille-helper` binary driven directly over protocol v1.  This measures
the helper translation/write path and the reconnect state machine; the daemon
end-to-end path (Reader, routing, L1 speech) lives in daemon_perf.py.
"""

from __future__ import annotations

import os
import signal
import sys
import time
from typing import Any

HERE = os.path.dirname(os.path.abspath(__file__))
BRAILLE_HARNESS = os.path.dirname(HERE)
if BRAILLE_HARNESS not in sys.path:
    sys.path.insert(0, BRAILLE_HARNESS)

import braille_proto as proto  # noqa: E402
from common import Result, make_run_dir  # noqa: E402
from helper_client import HelperClient  # noqa: E402
from scenarios import (  # noqa: E402
    ABC,
    HELLO,
    PRIVET,
    XYZ,
    ScenarioEnv,
    pad,
    show_presentation,
)
from perf_stats import summarize  # noqa: E402

# Golden liblouis 3.33 cells for "abcdefghij" with en-us-g1 (oracle checked).
ABCDEFGHIJ = [0x01, 0x03, 0x09, 0x19, 0x11, 0x0B, 0x1B, 0x13, 0x0A, 0x1A]
CURSOR_MASK = 0xC0  # default cursor style dots78 on an 8-dot display


def _wait_dots(env: ScenarioEnv, expected_cells: list[int], *, timeout: float = 1.0,
               after_seq: int = 0):
    return env.peer.wait_for_dots(
        pad(expected_cells, env.peer.cols * env.peer.rows),
        timeout=timeout,
        after_seq=after_seq,
    )


def _helper_setup(env: ScenarioEnv, *, config: dict[str, Any] | None = None):
    env.start_display(cols=20, rows=1)
    helper, link, _shown = env.start_helper(
        config=config,
        presentation=show_presentation(id=1, epoch=1, text="abc"),
    )
    frame = _wait_dots(env, ABC, timeout=2.0)
    if frame is None:
        raise AssertionError("baseline abc frame missing")
    return helper, link


def b1_focus_caret(env: ScenarioEnv, *, iterations: int = 200) -> dict[str, Any]:
    helper, link = _helper_setup(env)
    if link.kind != "ready":
        raise AssertionError(f"helper not Ready: {link}")

    focus_items = [
        ("abc", ABC, "en", "en"),
        ("hello", HELLO, "en", "en"),
        ("xyz", XYZ, "en", "en"),
        ("Привет", PRIVET, "ru", "ru"),
    ]
    focus_dots_ms: list[float] = []
    focus_shown_ms: list[float] = []
    focus_mismatch = 0
    focus_missing = 0
    next_id = 100
    prev_index = 0  # initial frame is "abc"
    for i in range(iterations):
        index = (prev_index + 1 + (i % (len(focus_items) - 1))) % len(focus_items)
        text, cells, ui_lang, lang = focus_items[index]
        prev_index = index
        seq = env.peer.frame_count()
        mark = helper.event_count()
        next_id += 1
        pres = show_presentation(
            id=next_id,
            epoch=next_id,
            text=text,
            ui_lang=ui_lang,
            lang=lang,
            style="literary",
            kind="focus",
        )
        t_send = helper.send_show(pres)
        shown = helper.wait_shown(id=next_id, timeout=1.0, since=mark)
        frame = _wait_dots(env, cells, timeout=1.0, after_seq=seq)
        if shown is not None:
            focus_shown_ms.append((shown.ts - t_send) * 1000.0)
        else:
            focus_missing += 1
        if frame is not None:
            focus_dots_ms.append((frame.timestamp - t_send) * 1000.0)
            if list(frame.cells[: len(cells)]) != cells:
                focus_mismatch += 1
        else:
            focus_missing += 1

    # Caret moves: same text, cursor overlay moves one cell at a time.
    caret_dots_ms: list[float] = []
    caret_shown_ms: list[float] = []
    caret_mismatch = 0
    caret_missing = 0
    prev_offset = None
    for i in range(iterations):
        offset = (i + 1) % len(ABCDEFGHIJ) if prev_offset is None else (prev_offset + 1) % len(ABCDEFGHIJ)
        if offset == prev_offset:
            offset = (offset + 1) % len(ABCDEFGHIJ)
        prev_offset = offset
        expected = list(ABCDEFGHIJ)
        expected[offset] |= CURSOR_MASK
        seq = env.peer.frame_count()
        mark = helper.event_count()
        next_id += 1
        pres = show_presentation(
            id=next_id,
            epoch=next_id,
            text="abcdefghij",
            ui_lang="en",
            lang="en",
            style="literary",
            kind="change",
            cursor=(0, offset),
        )
        t_send = helper.send_show(pres)
        shown = helper.wait_shown(id=next_id, timeout=1.0, since=mark)
        frame = _wait_dots(env, expected, timeout=1.0, after_seq=seq)
        if shown is not None:
            caret_shown_ms.append((shown.ts - t_send) * 1000.0)
        else:
            caret_missing += 1
        if frame is not None:
            caret_dots_ms.append((frame.timestamp - t_send) * 1000.0)
            if list(frame.cells[:10]) != expected:
                caret_mismatch += 1
        else:
            caret_missing += 1

    # Translation/cache costs: fresh text frames vs repeated cached frames.
    # A 64-char lowercase line (one scalar per cell in g1) with changing content
    # defeats the translation cache; the same presentation repeated hits it.
    alphabet = "abcdefghijklmnopqrstuvwxyz"
    fresh_shown: list[float] = []
    cached_shown: list[float] = []
    for i in range(iterations):
        # 64 scalars whose first display cells change every iteration, so the
        # vr driver actually emits a fresh Braille line to pace the loop.
        text = (f"{i:03d}:" + alphabet * 3)[:64]
        seq = env.peer.frame_count()
        mark = helper.event_count()
        next_id += 1
        pres = show_presentation(
            id=next_id,
            epoch=next_id,
            text=text,
            ui_lang="en",
            lang="en",
            style="literary",
            kind="change",
        )
        t_send = helper.send_show(pres)
        shown = helper.wait_shown(id=next_id, timeout=1.0, since=mark)
        # Wait for a frame so the next stimulus cannot race the previous write.
        env.peer.wait_for_frame(timeout=1.0, after_seq=seq)
        if shown is not None:
            fresh_shown.append((shown.ts - t_send) * 1000.0)
    cached_text = "the quick brown fox jumps over the lazy dog 0123456789"
    for i in range(iterations):
        mark = helper.event_count()
        next_id += 1
        pres = show_presentation(
            id=next_id,
            epoch=next_id,
            text=cached_text,
            ui_lang="en",
            lang="en",
            style="literary",
            kind="change",
        )
        t_send = helper.send_show(pres)
        shown = helper.wait_shown(id=next_id, timeout=1.0, since=mark)
        if shown is not None:
            cached_shown.append((shown.ts - t_send) * 1000.0)

    return {
        "focus_dots_ms": summarize(focus_dots_ms),
        "focus_shown_ms": summarize(focus_shown_ms),
        "caret_dots_ms": summarize(caret_dots_ms),
        "caret_shown_ms": summarize(caret_shown_ms),
        "translation_uncached_shown_ms": summarize(fresh_shown),
        "translation_cached_shown_ms": summarize(cached_shown),
        "mismatches": {
            "focus": focus_mismatch,
            "caret": caret_mismatch,
            "missing": focus_missing + caret_missing,
        },
        "raw": {
            "focus_dots_ms": focus_dots_ms,
            "focus_shown_ms": focus_shown_ms,
            "caret_dots_ms": caret_dots_ms,
            "caret_shown_ms": caret_shown_ms,
            "translation_uncached_shown_ms": fresh_shown,
            "translation_cached_shown_ms": cached_shown,
        },
    }


def b2_route_helper(env: ScenarioEnv, *, iterations: int = 200) -> dict[str, Any]:
    node = (3, 9, 42)
    spans = [
        proto.make_span((0, 10), {"kind": "linear", "node": node}, base=100),
    ]
    env.start_display(cols=20, rows=1)
    helper, link, shown = env.start_helper(
        config=proto.make_config(routing_keys=True),
        presentation=show_presentation(id=5, epoch=1, text="abcdefghij", spans=spans),
    )
    if link.kind != "ready":
        raise AssertionError(f"helper not Ready: {link}")
    frame0 = _wait_dots(env, ABCDEFGHIJ, timeout=2.0)
    if frame0 is None:
        raise AssertionError("initial routing frame missing")
    del shown

    route_to_helper_ms: list[float] = []
    route_to_dots_ms: list[float] = []
    missing_route = 0
    missing_dots = 0
    current_cell = 0
    next_id = 50
    current_present = 5
    for i in range(iterations):
        cell_1based = (i % 10) + 1
        mark = helper.event_count()
        t_inject = time.monotonic()
        env.peer.inject_route(cell_1based)
        ev = helper.wait_route(present=current_present, timeout=1.0, since=mark)
        if ev is None:
            missing_route += 1
        else:
            route_to_helper_ms.append((ev.ts - t_inject) * 1000.0)
            assert isinstance(ev.msg, proto.RouteMsg)
            expected_offset = 100 + (cell_1based - 1)
            if ev.msg.hit.kind != "caret" or ev.msg.hit.offset != expected_offset:
                raise AssertionError(
                    f"route cell {cell_1based} -> {ev.msg} (expected offset {expected_offset})"
                )

        # Scripted stand-in for the Reader's optimistic re-braille: send a new
        # presentation with the cursor at the routed cell, as the Reader does.
        new_cell = cell_1based - 1
        if new_cell == current_cell:
            # Same cell: force a distinct cursor to still exercise a write.
            new_cell = (current_cell + 1) % 10
        current_cell = new_cell
        expected = list(ABCDEFGHIJ)
        expected[new_cell] |= CURSOR_MASK
        seq = env.peer.frame_count()
        next_id += 1
        pres = show_presentation(
            id=next_id,
            epoch=2 + i,
            text="abcdefghij",
            spans=spans,
            kind="focus",
            cursor=(0, new_cell),
        )
        mark_show = helper.event_count()
        helper.send_show(pres)
        shown_ev = helper.wait_shown(id=next_id, timeout=1.0, since=mark_show)
        current_present = next_id
        frame = _wait_dots(env, expected, timeout=1.0, after_seq=seq)
        if shown_ev is None or frame is None:
            missing_dots += 1
        else:
            route_to_dots_ms.append((frame.timestamp - t_inject) * 1000.0)
        # Pace back-to-back vr lines (brltty 6.7 can drop unpaced input).
        time.sleep(0.002)

    return {
        "route_to_helper_ms": summarize(route_to_helper_ms),
        "route_to_scripted_rebraille_dots_ms": summarize(route_to_dots_ms),
        "missing": {"route": missing_route, "dots": missing_dots},
        "raw": {
            "route_to_helper_ms": route_to_helper_ms,
            "route_to_scripted_rebraille_dots_ms": route_to_dots_ms,
        },
    }


def b3_reconnect_helper(env: ScenarioEnv, *, iterations: int = 5, steady: int = 50) -> dict[str, Any]:
    helper, link = _helper_setup(env)
    if link.kind != "ready":
        raise AssertionError(f"helper not Ready: {link}")
    focus_items = [("hello", HELLO), ("xyz", XYZ), ("abc", ABC), ("Привет", PRIVET)]
    next_id = 500
    epoch = 20

    def steady_samples(count: int, kind: str) -> tuple[list[float], list[float]]:
        nonlocal next_id, epoch
        dots: list[float] = []
        shown_ms: list[float] = []
        for i in range(count):
            text, cells = focus_items[i % len(focus_items)]
            ui_lang = "ru" if text == "Привет" else "en"
            lang = ui_lang
            seq = env.peer.frame_count()
            mark = helper.event_count()
            next_id += 1
            epoch += 1
            pres = show_presentation(
                id=next_id,
                epoch=epoch,
                text=text,
                ui_lang=ui_lang,
                lang=lang,
                style="literary",
                kind=kind,
            )
            t_send = helper.send_show(pres)
            ev = helper.wait_shown(id=next_id, timeout=1.5, since=mark)
            fr = _wait_dots(env, cells, timeout=1.5, after_seq=seq)
            if ev is not None:
                shown_ms.append((ev.ts - t_send) * 1000.0)
            if fr is not None:
                dots.append((fr.timestamp - t_send) * 1000.0)
        return dots, shown_ms

    base_dots, base_shown = steady_samples(steady, "focus")
    reconnect: dict[str, list[float]] = {"unplug_replug_s": [], "brltty_restart_s": [], "helper_kill_s": []}
    lost_checks = 0
    for it in range(iterations):
        # --- unplug / replug ---
        seq = env.peer.frame_count()
        mark = helper.event_count()
        t_unplug = env.peer.unplug()
        lost = helper.wait_state(("lost", "disconnected"), timeout=1.5, since=mark)
        if lost is not None:
            lost_checks += 1
        sleep_for = max(0.0, 0.25 - (time.monotonic() - t_unplug))
        if sleep_for > 0:
            time.sleep(sleep_for)
        mark = helper.event_count()
        env.peer.replug(timeout=2.0)
        ready = env.wait_ready_dims(helper, 20, 1, timeout=2.0, since=mark)
        shown_ev = helper.wait_shown(id=next_id, timeout=2.0, since=mark)
        if ready is None or shown_ev is None:
            raise AssertionError(
                f"iteration {it}: replug ready={ready is not None} shown={shown_ev is not None}"
            )
        reconnect["unplug_replug_s"].append(shown_ev.ts - t_unplug)
        time.sleep(0.05)

        # --- brltty restart ---
        mark = helper.event_count()
        seq = env.peer.frame_count()
        old_pid = env.launcher.pid
        t_kill = env.launcher.kill()
        helper.wait_state(("lost", "disconnected"), timeout=1.5, since=mark)
        env.peer.wait_disconnected(timeout=1.5)
        env.launcher.start()
        if env.launcher.pid == old_pid:
            raise AssertionError("brltty PID unchanged")
        env.peer.replug(timeout=2.0)
        mark = helper.event_count()
        ready = env.wait_ready_dims(helper, 20, 1, timeout=2.0, since=mark)
        shown_ev = helper.wait_shown(id=next_id, timeout=2.0, since=mark)
        # brltty restart gets a fresh vr connection, so a frame must also arrive.
        fr = env.peer.wait_for_frame(timeout=2.0, after_seq=seq)
        if ready is None or shown_ev is None or fr is None:
            raise AssertionError(
                f"iteration {it}: brltty restart ready={ready is not None} "
                f"shown={shown_ev is not None} frame={fr is not None}"
            )
        reconnect["brltty_restart_s"].append(max(fr.timestamp, shown_ev.ts) - t_kill)
        time.sleep(0.05)

        # --- helper kill + replacement ---
        old_helper_pid = helper.pid
        seq = env.peer.frame_count()
        t_spawn = time.monotonic()
        helper.signal(signal.SIGKILL)
        helper.wait_exit(timeout=1.0)
        helper.close(timeout=0.2)
        replacement = env.new_helper()
        replacement.start()
        replacement.handshake(timeout=1.0)
        replacement.send_configure(proto.make_config())
        ready = replacement.wait_ready(timeout=2.0)
        if ready is None:
            raise AssertionError(f"iteration {it}: replacement not Ready")
        if replacement.pid == old_helper_pid:
            raise AssertionError("replacement reused helper PID")
        next_id += 1
        epoch += 1
        text, cells = focus_items[(steady + it) % len(focus_items)]
        ui_lang = "ru" if text == "Привет" else "en"
        mark = replacement.event_count()
        replacement.send_show(
            show_presentation(
                id=next_id,
                epoch=epoch,
                text=text,
                ui_lang=ui_lang,
                lang=ui_lang,
                style="literary",
                kind="focus",
            )
        )
        shown_ev = replacement.wait_shown(id=next_id, timeout=2.0, since=mark)
        fr = _wait_dots(env, cells, timeout=2.0, after_seq=seq)
        if shown_ev is None or fr is None:
            fr = env.peer.wait_for_frame(timeout=2.0, after_seq=seq)
        if shown_ev is None:
            raise AssertionError(f"iteration {it}: replacement Shown missing")
        fr_ts = fr.timestamp if fr is not None else shown_ev.ts
        reconnect["helper_kill_s"].append(max(fr_ts, shown_ev.ts) - t_spawn)
        helper = replacement
        time.sleep(0.05)

    post_dots, post_shown = steady_samples(steady, "focus")
    reconnect_summary = {k: summarize([v * 1000.0 for v in vals]) for k, vals in reconnect.items()}
    reconnect_max_s = {k: max(vals) if vals else None for k, vals in reconnect.items()}
    return {
        "baseline_dots_ms": summarize(base_dots),
        "baseline_shown_ms": summarize(base_shown),
        "post_event_dots_ms": summarize(post_dots),
        "post_event_shown_ms": summarize(post_shown),
        "reconnect_ms": reconnect_summary,
        "reconnect_max_s": reconnect_max_s,
        "lost_notifications_ok": lost_checks,
        "iterations": iterations,
        "raw": {
            "baseline_dots_ms": base_dots,
            "baseline_shown_ms": base_shown,
            "post_event_dots_ms": post_dots,
            "post_event_shown_ms": post_shown,
            "reconnect_s": reconnect,
        },
    }


def run_helper_perf(
    *,
    root: str,
    helper_binary: str,
    out_dir: str,
    profile: str,
    iterations: int,
    label: str,
) -> dict[str, Any]:
    from perf_stats import environment, write_report

    env_meta = environment(profile, helper_binary)
    results: dict[str, Any] = {}
    for name, fn in (
        ("b1", lambda e: b1_focus_caret(e, iterations=iterations)),
        ("b2", lambda e: b2_route_helper(e, iterations=iterations)),
        ("b3", lambda e: b3_reconnect_helper(e, iterations=max(3, min(5, iterations // 40 or 3)))),
    ):
        scenario_env = ScenarioEnv(root, f"perf-{name}", helper_binary)
        start = time.monotonic()
        try:
            metrics = fn(scenario_env)
            results[name] = {
                "status": "PASS",
                "duration_s": round(time.monotonic() - start, 3),
                "metrics": metrics,
            }
            print(f"PASS helper/{name}: duration={results[name]['duration_s']}s", flush=True)
        except Exception as exc:  # noqa: BLE001
            results[name] = {
                "status": "FAIL",
                "duration_s": round(time.monotonic() - start, 3),
                "error": f"{type(exc).__name__}: {exc}",
                "log_dir": scenario_env.dir,
            }
            print(f"FAIL helper/{name}: {type(exc).__name__}: {exc}", flush=True)
        finally:
            scenario_env.close()
    payload = {
        "kind": "braille-helper-perf",
        "label": label,
        "environment": env_meta,
        "results": results,
    }
    path = write_report(out_dir, "helper-perf", payload)
    payload["report_path"] = path
    return payload
