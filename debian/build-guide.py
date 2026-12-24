#!/usr/bin/env python3
"""Build the self-contained offline gorca-doc HTML tree (en/ru) for gorca-doc.

Uses docs/user-guide, docs/config-reference.md, README/README.ru and the generated help text.
No external URLs or assets are needed to read a page; all links are relative local files.
Slice 0.9d3 may later provide a richer guide generator; this wiring keeps the gorca-doc package
complete from the current docs.
"""

from __future__ import annotations

import argparse
import html
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from md2html import markdown_to_html, render_page  # noqa: E402


def slug(path: Path) -> str:
    return path.stem


def write_page(out: Path, rel: str, title: str, body: str, lang: str) -> None:
    dest = out / rel
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(render_page(title, body, lang), encoding="utf-8")


def nav(items: list[tuple[str, str]], up: str = "") -> str:
    links = " | ".join(f'<a href="{href}">{html.escape(label)}</a>' for label, href in items)
    return f'<nav aria-label="Documentation">{links or "<span>gorca</span>"}</nav>'


def convert_tree(root: Path, out: Path, lang: str, version: str, date: str, help_text: str) -> None:
    src = root / "docs" / "user-guide"
    pages: list[tuple[str, str]] = []
    files: list[tuple[Path, str]] = []
    if src.is_dir():
        for md in sorted(src.glob("*.md")):
            if md.stem.lower() == "readme":
                continue
            name = f"{md.stem}.html"
            files.append((md, name))
    cfg = root / "docs" / "config-reference.md"
    if cfg.is_file():
        files.append((cfg, "config-reference.html"))
    guide = root / "docs" / "guide" / "writing-a-plugin.md"
    if guide.is_file():
        files.append((guide, "writing-a-plugin.html"))
    readme_name = "about.html" if lang == "en" else "readme.html"
    readme = root / ("README.md" if lang == "en" else "README.ru.md")
    if readme.is_file():
        files.append((readme, readme_name))

    # Russian guide pages under docs/user-guide/ru or docs/ru, when present.
    ru_src = root / "docs" / "user-guide" / "ru"
    if lang == "ru" and ru_src.is_dir():
        for md in sorted(ru_src.glob("*.md")):
            if md.stem.lower() == "index":
                continue
            files.append((md, f"ru-{md.stem}.html"))

    for md, name in files:
        text = md.read_text(encoding="utf-8", errors="replace")
        title = md.stem
        for line in text.splitlines():
            m = re.match(r"^#\s+(.*)$", line)
            if m:
                title = m.group(1).strip()
                break
        page = markdown_to_html(text, title, lang)
        write_page(out, f"{lang}/{name}", title, page.split("<main>\n", 1)[1].rsplit("\n</main>", 1)[0], lang)
        pages.append((title, name))

    commands_md = src / "commands.md"
    if commands_md.is_file():
        # The user guide ships the maintained command reference (command table + en/ru catalogs,
        # including the CLI summary). Keep the raw `gorca --help` text as a separate page.
        cli_help = (
            "<h1>gorca --help output</h1>\n"
            f"<p>Captured from <code>gorca --help</code> (gorca {html.escape(version)}, "
            f"{html.escape(date)}).</p>\n"
            "<pre><code>" + html.escape(help_text) + "</code></pre>\n"
        )
        write_page(out, f"{lang}/cli-help.html", "gorca --help output", cli_help, lang)
        pages.append(("CLI help output", "cli-help.html"))
    else:
        commands = (
            "<h1>gorca command reference</h1>\n"
            f"<p>Generated from <code>gorca --help</code> (gorca {html.escape(version)}, {html.escape(date)}).</p>\n"
            "<pre><code>" + html.escape(help_text) + "</code></pre>\n"
        )
        write_page(out, f"{lang}/commands.html", "gorca command reference", commands, lang)
        pages.append(("Command reference", "commands.html"))

    quick_lines = [
        line.strip()
        for line in help_text.splitlines()
        if line.strip().startswith("gorca ")
    ]
    quick = (
        "<h1>gorca quick reference</h1>\n"
        f"<p>Core commands from <code>gorca --help</code>; the full reference is "
        '<a href="commands.html">commands.html</a>.</p>\n<ul>\n'
        + "\n".join(f"<li><code>{html.escape(x)}</code></li>" for x in quick_lines)
        + "\n</ul>\n"
    )
    write_page(out, f"{lang}/quick-reference.html", "gorca quick reference", quick, lang)
    pages.append(("Quick reference", "quick-reference.html"))

    links = [(title, name) for title, name in pages]
    if lang == "en":
        links.append(("Русская справка", "../ru/index.html"))
    else:
        links.append(("English guide", "../en/index.html"))
    index_name = "index.html"
    index_md = root / "docs" / "user-guide" / "README.md" if lang == "en" else ru_src / "index.md"
    if index_md.is_file():
        text = index_md.read_text(encoding="utf-8", errors="replace")
        index_page = markdown_to_html(text, "gorca documentation", lang)
        body = index_page.split("<main>\n", 1)[1].rsplit("\n</main>", 1)[0]
        body = nav(links) + "\n" + body
    else:
        readme_text = ""
        if readme.is_file():
            readme_text = markdown_to_html(
                readme.read_text(encoding="utf-8", errors="replace"),
                "gorca documentation",
                lang,
            )
        intro = ""
        if readme_text:
            intro = readme_text.split("<main>\n", 1)[1].rsplit("\n</main>", 1)[0]
        links_html = "\n".join(
            f'<li><a href="{html.escape(href)}">{html.escape(title)}</a></li>'
            for title, href in links
        )
        if lang == "en":
            heading = "<h1>gorca documentation</h1>\n"
            heading += "<p>Offline user guide. The full command list is in the command reference.</p>\n"
        else:
            heading = "<h1>Документация gorca</h1>\n"
            heading += "<p>Автономное руководство пользователя. Полный список команд — в справочнике команд (английский).</p>\n"
        body = nav(links) + "\n" + heading + f"<ul>\n{links_html}\n</ul>\n" + intro
    write_page(out, f"{lang}/{index_name}", "gorca documentation", body, lang)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", required=True)
    ap.add_argument("--help-file", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--version", required=True)
    ap.add_argument("--date", required=True)
    ap.add_argument("--ru-only", action="store_true")
    args = ap.parse_args()
    root = Path(args.root)
    out = Path(args.out)
    help_text = Path(args.help_file).read_text(encoding="utf-8", errors="replace")
    if not args.ru_only:
        convert_tree(root, out, "en", args.version, args.date, help_text)
    convert_tree(root, out, "ru", args.version, args.date, help_text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
