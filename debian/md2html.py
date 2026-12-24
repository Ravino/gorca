"""Small deterministic Markdown-to-HTML converter for offline gorca documentation.

Standard library only and no external assets (ADR-0012 section 2.2/gorca-doc). It supports the
constructs used by docs/user-guide and READMEs: headings, paragraphs, fenced code, lists,
blockquotes, simple tables, links, inline code, bold and emphasis.
"""

from __future__ import annotations

import html
import re
from typing import Any


def _inline(text: str) -> str:
    # Escape first; then restore our own tags from markdown constructs.
    out = html.escape(text, quote=False)
    code_spans: list[str] = []

    def stash_code(m: re.Match[str]) -> str:
        code_spans.append("<code>" + m.group(1) + "</code>")
        return f"\x00CODE{len(code_spans) - 1}\x00"

    out = re.sub(r"`([^`]+)`", stash_code, out)
    out = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", _link, out)
    out = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", out)
    out = re.sub(r"(?<!\*)\*([^*\n]+)\*(?!\*)", r"<em>\1</em>", out)
    for i, span in enumerate(code_spans):
        out = out.replace(f"\x00CODE{i}\x00", span)
    return out


def _link(m: re.Match[str]) -> str:
    label = _inline(m.group(1))
    url = html.escape(m.group(2), quote=True)
    if url.startswith(("http://", "https://", "mailto:", "#")):
        return f'<a href="{url}">{label}</a>'
    # Local docs: rewrite .md links to generated .html pages.
    if url.endswith(".md"):
        url = url[:-3] + ".html"
    return f'<a href="{url}">{label}</a>'


def _table_row(line: str) -> list[str]:
    s = line.strip()
    if s.startswith("|"):
        s = s[1:]
    if s.endswith("|"):
        s = s[:-1]
    return [c.strip() for c in s.split("|")]


def markdown_to_html(md: str, title: str, lang: str = "en") -> str:
    lines = md.replace("\r\n", "\n").split("\n")
    body: list[str] = []
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        stripped = line.strip()
        if not stripped:
            i += 1
            continue
        if stripped.startswith("```"):
            i += 1
            code: list[str] = []
            while i < n and not lines[i].strip().startswith("```"):
                code.append(lines[i])
                i += 1
            if i < n:
                i += 1
            body.append("<pre><code>" + html.escape("\n".join(code), quote=False) + "</code></pre>")
            continue
        m = re.match(r"^(#{1,6})\s+(.*)$", stripped)
        if m:
            level = len(m.group(1))
            body.append(f"<h{level}>{_inline(m.group(2).strip())}</h{level}>")
            i += 1
            continue
        if stripped in ("---", "***", "___"):
            body.append("<hr>")
            i += 1
            continue
        if stripped.startswith(">"):
            quote: list[str] = []
            while i < n and lines[i].strip().startswith(">"):
                quote.append(lines[i].strip()[1:].lstrip())
                i += 1
            body.append("<blockquote><p>" + _inline(" ".join(quote)) + "</p></blockquote>")
            continue
        # Simple pipe table.
        if (
            "|" in stripped
            and i + 1 < n
            and re.match(r"^\s*\|?[\s:|-]+\|[\s:|-]*$", lines[i + 1])
            and "-" in lines[i + 1]
        ):
            header = _table_row(lines[i])
            i += 2
            rows: list[list[str]] = []
            while i < n and "|" in lines[i] and lines[i].strip():
                rows.append(_table_row(lines[i]))
                i += 1
            parts = ["<table><thead><tr>"]
            parts += [f"<th>{_inline(c)}</th>" for c in header]
            parts.append("</tr></thead><tbody>")
            for row in rows:
                parts.append("<tr>" + "".join(f"<td>{_inline(c)}</td>" for c in row) + "</tr>")
            parts.append("</tbody></table>")
            body.append("".join(parts))
            continue
        m = re.match(r"^(\s*)([-*+]|\d+[.)])\s+(.*)$", line)
        if m:
            ordered = m.group(2)[0].isdigit()
            tag = "ol" if ordered else "ul"
            items: list[str] = []
            while i < n:
                mm = re.match(r"^(\s*)([-*+]|\d+[.)])\s+(.*)$", lines[i])
                if not mm or (mm.group(2)[0].isdigit()) != ordered:
                    break
                items.append("<li>" + _inline(mm.group(3).strip()) + "</li>")
                i += 1
            body.append(f"<{tag}>" + "".join(items) + f"</{tag}>")
            continue
        # Paragraph: consecutive non-blank, non-block-start lines.
        para: list[str] = []
        while i < n:
            s = lines[i].strip()
            if not s:
                break
            if para and (
                s.startswith(("```", "#", ">", "|"))
                or re.match(r"^([-*+]|\d+[.)])\s+", s)
                or s in ("---", "***", "___")
            ):
                break
            para.append(s)
            i += 1
        body.append("<p>" + _inline(" ".join(para)) + "</p>")
    content = "\n".join(body)
    return f"""<!doctype html>
<html lang="{html.escape(lang, quote=True)}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ max-width: 52rem; margin: 1.5rem auto; padding: 0 1rem; line-height: 1.55;
  font-family: system-ui, sans-serif; }}
nav, main {{ display: block; }}
nav {{ margin-bottom: 1.5rem; }}
a {{ color: LinkText; }}
code, pre {{ font-family: ui-monospace, monospace; }}
pre {{ overflow-x: auto; padding: 0.75rem; border: 1px solid GrayText; border-radius: 0.4rem; }}
table {{ border-collapse: collapse; width: 100%; }}
th, td {{ border: 1px solid GrayText; padding: 0.3rem 0.5rem; text-align: left; vertical-align: top; }}
</style>
</head>
<body>
<main>
{content}
</main>
</body>
</html>
"""


def render_page(title: str, body_html: str, lang: str = "en") -> str:
    """Render a page whose body is already generated HTML."""
    return f"""<!doctype html>
<html lang="{html.escape(lang, quote=True)}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ max-width: 52rem; margin: 1.5rem auto; padding: 0 1rem; line-height: 1.55;
  font-family: system-ui, sans-serif; }}
nav, main {{ display: block; }}
nav {{ margin-bottom: 1.5rem; }}
a {{ color: LinkText; }}
code, pre {{ font-family: ui-monospace, monospace; }}
pre {{ overflow-x: auto; padding: 0.75rem; border: 1px solid GrayText; border-radius: 0.4rem; }}
</style>
</head>
<body>
<main>
{body_html}
</main>
</body>
</html>
"""
