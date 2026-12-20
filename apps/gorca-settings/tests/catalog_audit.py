#!/usr/bin/python3
"""Static catalog and UI-literal audit for gorca-settings (SF-22 local guard).

Run with either Python interpreter (no D-Bus or display needed):

    /usr/bin/python3 apps/gorca-settings/tests/catalog_audit.py

Checks that en.msg and ru.msg have identical key sets, matching placeholders and the right
number of plural forms, that every literal key passed to `_()`/`t()` and every `title_key`
exists, and that widget text setters/constructors do not receive hard-coded literal UI text.
The Rust `xtask strings` scanner integration is tracked separately for S-8.
"""

from __future__ import annotations

import ast
import re
import sys
from pathlib import Path

APP = Path(__file__).resolve().parent.parent
PKG = APP / "gorca_settings"
CATALOG_DIR = APP / "i18n"

_PLACEHOLDER = re.compile(r"(?<!\{)\{([a-zA-Z0-9_]+)(?:#[^}]*)?\}")
_PLURAL = re.compile(r"\{([a-zA-Z0-9_]+)#([^}]*)\}")
_TEXT_SETTERS = {
    "set_title", "set_label", "set_tooltip_text", "set_subtitle", "set_heading",
    "set_description", "set_placeholder_text", "set_markup", "set_text",
}
_TEXT_KWARGS = {"label", "title", "subtitle", "tooltip", "description", "heading",
                "placeholder_text"}


def _parse_catalog(path: Path) -> tuple[dict[str, str], list[str]]:
    table: dict[str, str] = {}
    errors: list[str] = []
    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=" not in line:
            errors.append(f"{path.name}:{lineno}: line has no '='")
            continue
        key, value = (x.strip() for x in line.split("=", 1))
        if key in table:
            errors.append(f"{path.name}:{lineno}: duplicate key {key!r}")
        table[key] = value
    return table, errors


def _function_name(node: ast.Call) -> str:
    fn = node.func
    if isinstance(fn, ast.Attribute):
        return fn.attr
    if isinstance(fn, ast.Name):
        return fn.id
    return ""


def _is_catalog_call(node: ast.Call) -> bool:
    fn = node.func
    if not (isinstance(fn, ast.Name) and fn.id in {"_", "t"}):
        return False
    return bool(node.args) and isinstance(node.args[0], ast.Constant) \
        and isinstance(node.args[0].value, str)


def main() -> int:
    en, errors = _parse_catalog(CATALOG_DIR / "en.msg")
    ru, ru_errors = _parse_catalog(CATALOG_DIR / "ru.msg")
    errors.extend(ru_errors)
    for key in sorted(set(en) - set(ru)):
        errors.append(f"ru.msg missing key {key!r}")
    for key in sorted(set(ru) - set(en)):
        errors.append(f"en.msg missing key {key!r}")
    for key in sorted(set(en) & set(ru)):
        if set(_PLACEHOLDER.findall(en[key])) != set(_PLACEHOLDER.findall(ru[key])):
            errors.append(f"placeholder mismatch for {key!r}")
    for lang, table, want in (("en", en, 2), ("ru", ru, 3)):
        for key, value in table.items():
            for match in _PLURAL.finditer(value):
                if len(match.group(2).split("|")) != want:
                    errors.append(f"{lang}.msg {key!r}: plural form count is not {want}")

    for path in sorted(PKG.rglob("*.py")):
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
        except SyntaxError as exc:
            errors.append(f"{path.relative_to(APP)}: syntax error: {exc}")
            continue
        rel = path.relative_to(APP)
        for node in ast.walk(tree):
            if isinstance(node, ast.Call):
                if _is_catalog_call(node):
                    key = node.args[0].value
                    if key not in en:
                        errors.append(f"{rel}:{node.lineno}: catalog key {key!r} missing")
                    continue
                func = _function_name(node)
                if func in _TEXT_SETTERS and node.args:
                    arg = node.args[0]
                    if isinstance(arg, ast.Constant) and isinstance(arg.value, str) \
                            and arg.value.strip():
                        errors.append(f"{rel}:{node.lineno}: hard-coded {func} text {arg.value!r}")
                for kw in node.keywords:
                    if kw.arg in _TEXT_KWARGS and isinstance(kw.value, ast.Constant) \
                            and isinstance(kw.value.value, str) and kw.value.value.strip():
                        errors.append(
                            f"{rel}:{node.lineno}: hard-coded {kw.arg}= text {kw.value.value!r}"
                        )
            elif isinstance(node, ast.Assign):
                for target in node.targets:
                    if isinstance(target, ast.Name) and target.id == "title_key" \
                            and isinstance(node.value, ast.Constant) \
                            and isinstance(node.value.value, str):
                        if node.value.value not in en:
                            errors.append(
                                f"{rel}:{node.lineno}: title_key {node.value.value!r} missing"
                            )

    if errors:
        for err in errors:
            print(f"FAIL {err}", file=sys.stderr)
        print(f"FAIL catalog-audit: {len(errors)} error(s)", file=sys.stderr)
        return 1
    print(f"PASS catalog-audit: en={len(en)} ru={len(ru)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
