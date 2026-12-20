"""App-chrome catalog loader for gorca-settings.

The catalog format is the gorca `key = template` format: named placeholders `{name}`,
doubled braces for literal braces, and plural forms `{n#one|other}` (English) /
`{n#one|few|many}` (Russian). Setting labels, helps, option labels, command helps, cue
labels and diagnostic messages come from the daemon in the requested language; this
catalog holds only the settings app's own chrome.
"""

from __future__ import annotations

import re
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_CATALOG_DIRS = (
    _HERE.parent / "i18n",
    _HERE / "i18n",
)

_languages: dict[str, dict[str, str]] = {}
_current = "en"


def _plural_index(n: int, lang: str) -> int:
    n = abs(int(n))
    if lang == "ru":
        if n % 10 == 1 and n % 100 != 11:
            return 0
        if 2 <= n % 10 <= 4 and not 12 <= n % 100 <= 14:
            return 1
        return 2
    return 0 if n == 1 else 1


def _render(template: str, lang: str, kwargs: dict[str, Any]) -> str:
    out: list[str] = []
    i = 0
    n = len(template)
    while i < n:
        ch = template[i]
        if ch == "{" and i + 1 < n and template[i + 1] == "{":
            out.append("{")
            i += 2
            continue
        if ch == "}" and i + 1 < n and template[i + 1] == "}":
            out.append("}")
            i += 2
            continue
        if ch == "{":
            end = template.find("}", i + 1)
            if end < 0:
                out.append(ch)
                i += 1
                continue
            body = template[i + 1:end]
            i = end + 1
            if "#" in body:
                name, forms = body.split("#", 1)
                val = kwargs.get(name, 0)
                try:
                    idx = _plural_index(int(val), lang)
                except (TypeError, ValueError):
                    idx = 0
                parts = forms.split("|")
                out.append(parts[idx] if idx < len(parts) else parts[-1])
            else:
                val = kwargs.get(body, "")
                out.append(str(val))
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def load_catalogs() -> dict[str, dict[str, str]]:
    global _languages
    if _languages:
        return _languages
    loaded: dict[str, dict[str, str]] = {}
    for lang in ("en", "ru"):
        table: dict[str, str] = {}
        for base in _CATALOG_DIRS:
            path = base / ("%s.msg" % lang)
            if not path.is_file():
                continue
            for raw in path.read_text(encoding="utf-8").splitlines():
                line = raw.strip()
                if not line or line.startswith("#"):
                    continue
                if "=" not in line:
                    continue
                key, value = line.split("=", 1)
                key = key.strip()
                value = value.strip()
                if key in table:
                    continue
                table[key] = value
            break
        loaded[lang] = table
    _languages = loaded
    return _languages


def set_language(lang: str | None) -> str:
    global _current
    base = (lang or "en").strip().lower().replace("_", "-").split("-")[0]
    if base not in ("en", "ru"):
        base = "en"
    load_catalogs()
    _current = base
    return base


def language() -> str:
    return _current


def t(catalog_key: str, **kwargs: Any) -> str:
    catalogs = load_catalogs()
    table = catalogs.get(_current, {})
    template = table.get(catalog_key)
    if template is None:
        template = catalogs.get("en", {}).get(catalog_key, catalog_key)
    return _render(template, _current, kwargs)


def _underscore(catalog_key: str, **kwargs: Any) -> str:
    return t(catalog_key, **kwargs)


# Short alias used throughout the app: all user-facing chrome strings go through `_("key")`.
_ = _underscore


__all__ = ["_", "t", "set_language", "language", "load_catalogs"]

_PLACEHOLDER_RE = re.compile(r"(?<!\{)\{([a-zA-Z0-9_]+)(?:#[^}]*)?\}")


def catalog_keys() -> tuple[set[str], set[str]]:
    catalogs = load_catalogs()
    return set(catalogs.get("en", {})), set(catalogs.get("ru", {}))
