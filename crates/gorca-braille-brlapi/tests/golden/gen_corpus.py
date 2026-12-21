#!/usr/bin/python3 -I
# SPDX-License-Identifier: GPL-3.0-or-later
"""Generate the golden liblouis corpus (ADR-0009 section 14.2).

Run with the system Python (PyGObject/louis installed system-wide):
    /usr/bin/python3 -I tests/golden/gen_corpus.py > tests/golden/tables.tsv

The generated file pins the liblouis and liblouis-data versions and is committed; the Rust
golden test compares the helper's real liblouis wrapper against it and reports SKIP explicitly
when liblouis is absent.
"""

import louis
import subprocess
import sys

PINNED = "3.33.0"


def pkg_version(name):
    try:
        out = subprocess.check_output(
            ["dpkg-query", "-W", "-f=${Version}", name], text=True
        ).strip()
        return out
    except Exception:
        return "unknown"


def escape(text):
    out = []
    for ch in text:
        if ch == "\\":
            out.append("\\\\")
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\t":
            out.append("\\t")
        elif ch == "\r":
            out.append("\\r")
        elif ord(ch) < 0x20 or ord(ch) == 0x7F:
            out.append("\\u{%04X}" % ord(ch))
        else:
            out.append(ch)
    return "".join(out)


def fmt_ints(values):
    return "-" if not values else ",".join(str(v) for v in values)


def fmt_cells(words):
    if not words:
        return "-"
    return ",".join("%02x" % (ord(w) & 0xFF) for w in words)


def overflow_count(words):
    return sum(1 for w in words if (ord(w) & 0x7F00) != 0)


def lang_for(table):
    return "ru" if table.startswith("ru") else "en"


ROWS = []


def add(row_id, table, lang, text, flags=4, cursor=None, fallback="none"):
    ROWS.append(
        {
            "id": row_id,
            "table": table,
            "lang": lang,
            "text": text,
            "flags": flags,
            "cursor": cursor,
            "fallback": fallback,
        }
    )


TABLES = [
    ("ru-litbrl.ctb", "ru"),
    ("ru.ctb", "ru"),
    ("ru-ru-g1.ctb", "ru"),
    ("en-us-g1.ctb", "en"),
    ("en-us-g2.ctb", "en"),
    ("en-ueb-g1.ctb", "en"),
    ("en-ueb-g2.ctb", "en"),
    ("en-us-comp8.ctb", "en"),
]

# Basic per-table coverage: empty, spaces, capitals, punctuation, digits, mixed, unknown.
for table, lang in TABLES:
    key = table.replace(".", "_")
    add(f"{key}_empty", table, lang, "")
    add(f"{key}_spaces", table, lang, "   ")
    add(f"{key}_tab", table, lang, "a\tb")
    if lang == "ru":
        add(f"{key}_caps", table, lang, "АБВГДЕЁЖЗИЙ КЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ абвгдеёжзий")
        add(f"{key}_punct", table, lang, "Привет, мир! Как дела? (тест): «да»; 100%.")
        add(f"{key}_digits", table, lang, "1234567890 42+7=49 (1 234 567)")
        add(f"{key}_mixed", table, lang, "Привет world 123 тест Hello")
        add(f"{key}_latin_caps", table, lang, "Hello WORLD ABC xyz")
        add(f"{key}_unknown", table, lang, "aé中\U0001F600b⠁")
    else:
        add(f"{key}_caps", table, lang, "Hello WORLD AbCdEf XYZ")
        add(f"{key}_punct", table, lang, "Hello, world! It's 100% (test): [ok]; \"quoted\".")
        add(f"{key}_digits", table, lang, "1234567890 42 + 7 = 49 (1,234)")
        add(f"{key}_mixed", table, lang, "Hello world 123 test Привет")
        add(f"{key}_cyrillic_caps", table, lang, "Привет МИР тест")
        add(f"{key}_unknown", table, lang, "aé中\U0001F600b⠁")

# Contractions with the cursor in/out of contractions (mode 4 and compbrlAtCursor mode 6).
for table in ("en-us-g2.ctb", "en-ueb-g2.ctb", "ru-ru-g1.ctb", "en-us-g1.ctb", "en-us-comp8.ctb"):
    key = table.replace(".", "_")
    text = (
        "Hello world, the quick brown fox."
        if table != "ru-ru-g1.ctb"
        else "Привет мир, это тест."
    )
    for flags in (4, 6):
        for cursor in (None, 0, 1, 2, 5, 6, 10, 13, 17, 21, 25, 28, 34):
            if cursor is not None and cursor >= len(text):
                continue
            mode = "c" if flags == 6 else "p"
            cur = "n" if cursor is None else str(cursor)
            add(f"{key}_contr_{mode}_{cur}", table, lang_for(table), text, flags, cursor)

# Mode flags: noContractions (1|4=5) and noUndefined (128|4=132) on contracted tables.
for table in ("en-us-g2.ctb", "en-ueb-g2.ctb"):
    key = table.replace(".", "_")
    text = "Hello world, the quick brown fox."
    add(f"{key}_nocontr", table, "en", text, 5, 6)
    add(f"{key}_nodots_nd", table, "en", "a中\U0001F600b", 132, 0)

# Long lines (500 scalars) for the registry tables.
for table in ("en-us-g1.ctb", "en-us-g2.ctb", "ru-litbrl.ctb", "ru.ctb"):
    key = table.replace(".", "_")
    unit = (
        "The quick brown fox jumps over the lazy dog. "
        if table.startswith("en")
        else "Съешь же ещё этих мягких французских булок, да выпей чаю. "
    )
    text = (unit * 20)[:500]
    add(f"{key}_long500_n", table, lang_for(table), text, 4, None)
    add(f"{key}_long500_c", table, lang_for(table), text, 4, 250)
    add(f"{key}_long500_last", table, lang_for(table), text, 4, 499)

# Bad table names (semantic validation failures).
add("bad_table_en", "no-such-table.ctb", "en", "Hello", 4, None)
add("bad_table_ru", "no-such-table-ru.ctb", "ru", "Привет", 4, None)
add("bad_table_path", "../ru.ctb", "ru", "Привет", 4, None)

# 6-dot fallback: computer requests resolve to the language's literary table and cells are
# masked to six dots by the effective-dots policy.
add("sixdot_en_hello", "en-us-comp8.ctb", "en", "Hello World 123!", 4, None, "six_dot_literary")
add("sixdot_en_caps", "en-us-comp8.ctb", "en", "Hello WORLD", 4, 0, "six_dot_literary")
add("sixdot_ru_privet", "ru.ctb", "ru", "Привет мир 123", 4, None, "six_dot_literary")
add("sixdot_ru_caps", "ru.ctb", "ru", "ПРИВЕТ Мир", 4, 3, "six_dot_literary")

# A few cursor-inside/at-start tests for single characters and spaces.
for table, lang in TABLES:
    key = table.replace(".", "_")
    add(f"{key}_space_cursor", table, lang, " a ", 4, 1)
    add(f"{key}_punct_cursor", table, lang, "!?.", 4, 2)


SIX_DOT_RESOLUTION = {
    "en-us-comp8.ctb": "en-us-g1.ctb",
    "ru.ctb": "ru-litbrl.ctb",
}

HEADER = [
    "# gorca braille golden corpus (ADR-0009 section 14.2)",
    f"# liblouis_version: {louis.version()}",
    f"# liblouis_data: {pkg_version('liblouis-data')}",
    "# generated_by: /usr/bin/python3 -I tests/golden/gen_corpus.py",
    "# columns: id\\ttable\\tlang\\tflags\\ttext\\tcursor\\tfallback\\texpect\\texpect_table\\tcells\\tcell_src\\tsrc_cell\\tcursor_cell\\tdots_overflow",
]


def main():
    if louis.version() != PINNED:
        print(f"error: expected liblouis {PINNED}, found {louis.version()}", file=sys.stderr)
        return 1
    print("\n".join(HEADER))
    for row in ROWS:
        table = row["table"]
        text = row["text"]
        flags = row["flags"]
        cursor = row["cursor"]
        fallback = row["fallback"]
        expect_table = table
        expect = "ok"
        cells = "-"
        cell_src = "-"
        src_cell = "-"
        cursor_cell = "-"
        overflow = 0
        if fallback == "six_dot_literary":
            expect_table = SIX_DOT_RESOLUTION[table]
        if ".." in table or "/" in table or fallback == "table_unavailable":
            expect = "table_unavailable"
            expect_table = ""
        else:
            try:
                louis.checkTable([expect_table])
            except Exception:
                expect = "table_unavailable"
                expect_table = ""
            else:
                try:
                    out, inpos, outpos, cur_out = louis.translate(
                        [expect_table],
                        text,
                        None,
                        cursor if cursor is not None else 0,
                        mode=flags,
                    )
                except Exception:
                    expect = "table_unavailable"
                    expect_table = ""
                else:
                    raw_out = out
                    overflow = overflow_count(raw_out)
                    if fallback == "six_dot_literary":
                        out = "".join(chr(ord(ch) & 0x3F) for ch in raw_out)
                    cells = fmt_cells(out)
                    cell_src = fmt_ints(inpos)
                    src_cell = fmt_ints(outpos)
                    cursor_cell = "-" if cursor is None else str(cur_out)
        fields = [
            row["id"],
            table,
            row["lang"],
            str(flags),
            escape(text),
            "-" if cursor is None else str(cursor),
            fallback,
            expect,
            expect_table,
            cells,
            cell_src,
            src_cell,
            cursor_cell,
            str(overflow),
        ]
        print("\t".join(fields))
    return 0


if __name__ == "__main__":
    sys.exit(main())
