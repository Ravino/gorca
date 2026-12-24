#!/usr/bin/env python3
"""Build THIRD-PARTY-LICENSES.html for the gorca package.

At release time the canonical file is generated with cargo-about
(`cargo about generate about.hbs > THIRD-PARTY-LICENSES.html`). This deterministic fallback
renders THIRD-PARTY.md and the licence files from the source tree so the .deb always carries
the notices even in an offline build without cargo-about.
"""

from __future__ import annotations

import argparse
import html
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from md2html import render_page  # noqa: E402


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--version", required=True)
    ap.add_argument("--date", required=True)
    args = ap.parse_args()
    root = Path(args.root)
    tp = root / "THIRD-PARTY.md"
    body = [f"<h1>gorca third-party licences and notices</h1>",
            f"<p>gorca {html.escape(args.version)}, generated {html.escape(args.date)}.</p>"]
    if tp.is_file():
        # Reuse the Markdown renderer for the notices body.
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        from md2html import markdown_to_html
        page = markdown_to_html(tp.read_text(encoding="utf-8", errors="replace"), "THIRD-PARTY", "en")
        body.append(page.split("<main>\n", 1)[1].rsplit("\n</main>", 1)[0])
    for name, heading in [
        ("LICENSE", "GNU General Public License v3"),
        ("LICENSE-MIT", "MIT licence"),
        ("LICENSE-APACHE", "Apache License 2.0"),
        ("LICENSE-EXCEPTION", "GPL section 7 additional permission (DRAFT)"),
        ("LICENSE-libxkbcommon", "libxkbcommon 1.7.0 licence"),
    ]:
        p = root / name
        if p.is_file():
            body.append(f"<h2>{html.escape(heading)}</h2>")
            body.append("<pre><code>" + html.escape(p.read_text(encoding="utf-8", errors="replace")) + "</code></pre>")
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(render_page("gorca third-party licences", "\n".join(body), "en"), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
