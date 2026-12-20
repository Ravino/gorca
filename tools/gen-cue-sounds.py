#!/usr/bin/env python3
# SPDX-License-Identifier: CC0-1.0
"""Generate gorca's default cue sound theme (ADR-0033): `packaging/sounds/default/<cue>.wav`.

Pure standard library, deterministic: the same script always writes the same bytes. The sounds
are synthesised here (sine partials under an exponential envelope), so they carry no third-party
licence; the script and its output are released under CC0-1.0.

Usage: tools/gen-cue-sounds.py [OUTPUT_DIR]
"""
import math
import struct
import sys
import wave

RATE = 44100


def tone(freq, ms, amp, decay_ms, partials=((1.0, 1.0),), release_ms=0.0):
    """One decaying tone with a 2 ms attack (and an optional linear release) so there is no click."""
    n = int(RATE * ms / 1000)
    attack = int(RATE * 0.002)
    release = int(RATE * release_ms / 1000) if release_ms > 0.0 else 0
    out = []
    for i in range(n):
        t = i / RATE
        env = math.exp(-t * 1000.0 / decay_ms)
        if i < attack:
            env *= i / attack
        if release > 0 and i >= n - release:
            env *= (n - 1 - i) / release
        s = sum(a * math.sin(2 * math.pi * freq * m * t) for m, a in partials)
        out.append(amp * env * s / sum(a for _, a in partials))
    return out


def silence(ms):
    return [0.0] * int(RATE * ms / 1000)


def write(path, samples):
    peak = max(abs(s) for s in samples) or 1.0
    assert peak <= 1.0, peak
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", int(s * 32767)) for s in samples))


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "packaging/sounds/default"
    # boundary: a short low "thunk" (the caret met a wall).
    write(f"{out}/boundary.wav", tone(180, 90, 0.55, 28, ((1, 1.0), (2, 0.35))))
    # busy: two soft high ticks ("still working"), quiet enough to sit under speech.
    tick = tone(1320, 45, 0.30, 12, ((1, 1.0), (2, 0.2)))
    write(f"{out}/busy.wav", tick + silence(110) + tick)
    # addon-keys-on / addon-keys-off (ADR-0032): the page has the arrows now / the reader has them
    # again. A short two-note step up and down, a fifth apart, soft: it follows the item that was
    # just spoken without covering it.
    low = tone(660, 55, 0.35, 22, ((1, 1.0), (2, 0.15)))
    high = tone(990, 70, 0.35, 28, ((1, 1.0), (2, 0.15)))
    write(f"{out}/addon-keys-on.wav", low + high)
    write(f"{out}/addon-keys-off.wav", high[:int(RATE * 0.055)] + low)
    # input-pinned (ADR-0032 UP-8): a site or application entered pinned focus mode. Three short
    # rising notes, distinct from the two-note add-on steps, still under 300 ms.
    note = lambda f, ms: tone(f, ms, 0.30, 24, ((1, 1.0), (2, 0.12)))
    write(
        f"{out}/input-pinned.wav",
        note(784, 55) + note(988, 55) + note(1319, 75),
    )
    # mode-browse / mode-focus (ADR-0017): a two-note step down into the page and back up to
    # the widget, a fifth apart, the reverse of each other.
    browse_note = lambda f, ms: tone(f, ms, 0.32, 22, ((1, 1.0), (2, 0.15)))
    write(f"{out}/mode-browse.wav", browse_note(523, 64) + browse_note(392, 76))
    write(f"{out}/mode-focus.wav", browse_note(392, 64) + browse_note(523, 76))
    # error: two low, slightly rough pulses ("this did not work").
    err = tone(196, 82, 0.36, 32, ((1, 1.0), (3, 0.30)))
    write(f"{out}/error.wav", err + silence(40) + err)
    # actions (ADR-0028 §2.2.1): a single soft bell for "has actions" (the hint cue mode).
    write(f"{out}/actions.wav", tone(1047, 95, 0.30, 34, ((1, 1.0), (2, 0.35), (3, 0.15))))
    # confirm (ADR-0028 VS-8): a low two-note falling pair for the destructive warning cue mode.
    write(
        f"{out}/confirm.wav",
        tone(330, 65, 0.36, 28, ((1, 1.0), (3, 0.25)))
        + tone(262, 80, 0.36, 35, ((1, 1.0), (3, 0.25))),
    )
    # lock-on / lock-off: a short two-note rise and fall for the lock keys.
    lock = lambda f, ms: tone(f, ms, 0.30, 18, ((1, 1.0), (2, 0.12)))
    write(f"{out}/lock-on.wav", lock(1047, 42) + lock(1319, 46))
    write(f"{out}/lock-off.wav", lock(1319, 42) + lock(1047, 46))
    # capital: one short soft blip for a capital letter spoken alone (Overlap backends only).
    write(f"{out}/capital.wav", tone(880, 35, 0.26, 11, ((1, 1.0), (2, 0.12))))
    # indent-00..indent-47 (CU-6): 40 ms tones, a quarter-tone per step from 220 Hz
    # (NVDA's formula 220 Hz * 2^(step/24)), with a short release so no click escapes.
    for step in range(48):
        f = 220.0 * (2.0 ** (step / 24.0))
        write(
            f"{out}/indent-{step:02d}.wav",
            tone(f, 40, 0.30, 18, ((1, 1.0), (2, 0.10)), release_ms=1.0),
        )
    # progress-0..progress-9 (CU-7): 10 ms ticks around 98 + percent * 5.4 Hz (one per 10 %
    # bucket), quieter than the indent tones and click-free.
    for bucket in range(10):
        percent = bucket * 10
        f = 98.0 + percent * 5.4
        write(
            f"{out}/progress-{bucket}.wav",
            tone(f, 10, 0.24, 6, ((1, 1.0),), release_ms=1.5),
        )


if __name__ == "__main__":
    main()
