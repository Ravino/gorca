#!/usr/bin/env python3
"""Generate gorca(1) deterministically from `gorca --help` (ADR-0012 section 2.2)."""

from __future__ import annotations

import argparse
from pathlib import Path


def roff(text: str) -> str:
    text = text.replace("\\", "\\e")
    text = text.replace("-", "\\-")
    if text.startswith((".", "'")):
        text = "\\&" + text
    return text


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--help-file", required=True)
    ap.add_argument("--version", required=True)
    ap.add_argument("--date", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    help_text = Path(args.help_file).read_text(encoding="utf-8", errors="replace").rstrip("\n")
    lines = help_text.split("\n")
    title = lines[0].strip() if lines else "gorca - a screen reader for Linux"
    out = [
        f'.TH GORCA 1 "{roff(args.date)}" "gorca {roff(args.version)}" "User Commands"',
        ".SH NAME",
        roff(title).replace("\\- a ", " \\- a ", 1).replace(" - a ", " \\- a ", 1),
        ".SH SYNOPSIS",
        ".B gorca",
        ".RI [ options ]",
        ".SH DESCRIPTION",
        "gorca is an asynchronous screen reader for Linux GNOME. It reads the AT\\-SPI2",
        "accessibility bus and speaks through speech\\-dispatcher or voicego; braille output",
        "goes through the optional gorca\\-braille\\-helper sidecar. The configuration file",
        "and user state live under $XDG_CONFIG_HOME/gorca, $XDG_STATE_HOME/gorca and",
        "$XDG_DATA_HOME/gorca.",
        ".SH USAGE AND OPTIONS",
        ".nf",
    ]
    for line in lines[1:]:
        out.append(roff(line) if line else "")
    out += [
        ".fi",
        ".SH FILES",
        ".TP",
        ".I /etc/gorca/shell-helper.json",
        "Optional root\\-owned allow\\-list for the GNOME Shell helper extension.",
        ".TP",
        ".I /usr/lib/gorca/addons/",
        "Pinned first\\-party add\\-on packages (read at daemon start).",
        ".TP",
        ".I /usr/share/gorca/sounds/default/",
        "Default cue sound theme.",
        ".TP",
        ".I /usr/share/doc/gorca-doc/html/",
        "Offline user guide and command reference (from gorca-doc).",
        ".SH ENVIRONMENT",
        "See gorca(1) USAGE AND OPTIONS and docs/config\\-reference.md for GORCA_* settings,",
        "GORCA_CONFIG, GORCA_SOUND_THEME, GORCA_BRAILLE_HELPER and the XDG base directories.",
        ".SH SEE ALSO",
        "systemd.user.services(5), speech\\-dispatcher(1), at\\-spi2\\-core(7).",
    ]
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text("\n".join(out) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
