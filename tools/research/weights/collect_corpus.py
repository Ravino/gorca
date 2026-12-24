#!/usr/bin/env python3
"""Collect a local multilingual, multi-source, multi-view corpus from real local apps.

Everything is synthetic scenario content authored here and rendered/read back through real
applications in isolated private sessions (tools/private-session.sh): Chromium, Firefox ESR,
GTK 4 and GTK 3 applications, the AccessKit test producer (dual_app.py) and the fakeapp review
scenario. The owner's live desktop, session and a11y bus are never touched; extraction is
read-only AT-SPI inside a fresh headless session, one GUI app per session, killing only the
recorded child process group.

Outputs go to an ignored local directory (default ~/.local/share/gorca-training/corpus-v1/):
raw extractions, per-source fixture JSONs, gorca `debug graph-export` / `debug content-export`
JSONL, the combined `corpus.json` used by train_weights_v2.py, and a privacy report. No file
here is committed; a small sanitized sample fixture may be written under tools/research/weights/
fixtures/ for future repo tests (synthetic text only, no personal data).

Usage:
    python3 tools/research/weights/collect_corpus.py --out ~/.local/share/gorca-training/corpus-v1
    python3 tools/research/weights/collect_corpus.py --build-only --work <dir>   # reuse raw extractions
"""
from __future__ import annotations

import argparse
import hashlib
import html
import json
import os
import re
import shutil
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
EXTRACT = ROOT / "tools/research/weights/atspi_extract.py"
PRIVATE = ROOT / "tools/private-session.sh"
GORCA_BIN = ROOT / "target/debug/gorca"

# --------------------------------------------------------------------------- topics and languages

LANGUAGES = ["en", "ru", "de", "zh", "ar"]
FIT_TOPICS = [f"t{i:02d}" for i in range(1, 9)]
VAL_TOPICS = [f"t{i:02d}" for i in range(9, 13)]
HELDOUT_TOPICS = [f"t{i:02d}" for i in range(13, 17)]
ALL_TOPICS = FIT_TOPICS + VAL_TOPICS + HELDOUT_TOPICS

# Each topic: English code identifiers plus localized keywords (4 per language).
TOPICS = {
    "t01": {"name": "gardening", "en": ["garden", "watering", "tomato", "soil"],
            "ru": ["сад", "полив", "помидор", "почва"], "de": ["garten", "gießen", "tomate", "boden"],
            "zh": ["花园", "浇水", "番茄", "土壤"], "ar": ["حديقة", "سقي", "طماطم", "تربة"]},
    "t02": {"name": "cooking", "en": ["kitchen", "recipe", "oven", "dough"],
            "ru": ["кухня", "рецепт", "духовка", "тесто"], "de": ["küche", "rezept", "ofen", "teig"],
            "zh": ["厨房", "食谱", "烤箱", "面团"], "ar": ["مطبخ", "وصفة", "فرن", "عجين"]},
    "t03": {"name": "astronomy", "en": ["telescope", "orbit", "planet", "comet"],
            "ru": ["телескоп", "орбита", "планета", "комета"],
            "de": ["teleskop", "umlaufbahn", "planet", "komet"],
            "zh": ["望远镜", "轨道", "行星", "彗星"], "ar": ["تلسكوب", "مدار", "كوكب", "مذنب"]},
    "t04": {"name": "banking", "en": ["account", "credit", "interest", "payment"],
            "ru": ["счёт", "кредит", "процент", "платёж"],
            "de": ["konto", "kredit", "zinsen", "zahlung"],
            "zh": ["账户", "贷款", "利息", "付款"], "ar": ["حساب", "ائتمان", "فائدة", "دفع"]},
    "t05": {"name": "medicine", "en": ["clinic", "patient", "dosage", "therapy"],
            "ru": ["клиника", "пациент", "дозировка", "терапия"],
            "de": ["klinik", "patient", "dosierung", "therapie"],
            "zh": ["诊所", "病人", "剂量", "治疗"], "ar": ["عيادة", "مريض", "جرعة", "علاج"]},
    "t06": {"name": "law", "en": ["contract", "court", "clause", "lawyer"],
            "ru": ["договор", "суд", "пункт", "адвокат"],
            "de": ["vertrag", "gericht", "klausel", "anwalt"],
            "zh": ["合同", "法院", "条款", "律师"], "ar": ["عقد", "محكمة", "بند", "محامي"]},
    "t07": {"name": "travel", "en": ["airport", "luggage", "passport", "hotel"],
            "ru": ["аэропорт", "багаж", "паспорт", "отель"],
            "de": ["flughafen", "gepäck", "reisepass", "hotel"],
            "zh": ["机场", "行李", "护照", "酒店"], "ar": ["مطار", "أمتعة", "جواز", "فندق"]},
    "t08": {"name": "music", "en": ["guitar", "melody", "rhythm", "concert"],
            "ru": ["гитара", "мелодия", "ритм", "концерт"],
            "de": ["gitarre", "melodie", "rhythmus", "konzert"],
            "zh": ["吉他", "旋律", "节奏", "音乐会"], "ar": ["غيتار", "لحن", "إيقاع", "حفلة"]},
    "t09": {"name": "programming", "en": ["function", "compiler", "memory", "thread"],
            "ru": ["функция", "компилятор", "память", "поток"],
            "de": ["funktion", "compiler", "speicher", "thread"],
            "zh": ["函数", "编译器", "内存", "线程"], "ar": ["دالة", "مترجم", "ذاكرة", "خيط"]},
    "t10": {"name": "chemistry", "en": ["molecule", "reaction", "acid", "catalyst"],
            "ru": ["молекула", "реакция", "кислота", "катализатор"],
            "de": ["molekül", "reaktion", "säure", "katalysator"],
            "zh": ["分子", "反应", "酸", "催化剂"], "ar": ["جزيء", "تفاعل", "حمض", "محفز"]},
    "t11": {"name": "architecture", "en": ["bridge", "concrete", "arch", "foundation"],
            "ru": ["мост", "бетон", "арка", "фундамент"],
            "de": ["brücke", "beton", "bogen", "fundament"],
            "zh": ["桥梁", "混凝土", "拱门", "地基"], "ar": ["جسر", "خرسانة", "قوس", "أساس"]},
    "t12": {"name": "history", "en": ["empire", "archive", "century", "treaty"],
            "ru": ["империя", "летопись", "век", "союз"],
            "de": ["reich", "archiv", "jahrhundert", "vertrag"],
            "zh": ["帝国", "档案", "世纪", "条约"], "ar": ["إمبراطورية", "أرشيف", "قرن", "معاهدة"]},
    "t13": {"name": "botany", "en": ["leaf", "root", "pollen", "forest"],
            "ru": ["лист", "корень", "пыльца", "лес"],
            "de": ["blatt", "wurzel", "pollen", "wald"],
            "zh": ["叶子", "根", "花粉", "森林"], "ar": ["ورقة", "جذر", "حبوب", "غابة"]},
    "t14": {"name": "sports", "en": ["stadium", "player", "referee", "score"],
            "ru": ["стадион", "игрок", "судья", "счёт"],
            "de": ["stadion", "spieler", "schiedsrichter", "ergebnis"],
            "zh": ["体育场", "球员", "裁判", "比分"], "ar": ["ملعب", "لاعب", "حكم", "نتيجة"]},
    "t15": {"name": "energy", "en": ["solar", "battery", "grid", "turbine"],
            "ru": ["солнце", "батарея", "сеть", "турбина"],
            "de": ["solar", "batterie", "netz", "turbine"],
            "zh": ["太阳能", "电池", "电网", "涡轮"], "ar": ["شمسي", "بطارية", "شبكة", "توربين"]},
    "t16": {"name": "transport", "en": ["railway", "signal", "cargo", "station"],
            "ru": ["дорога", "сигнал", "груз", "станция"],
            "de": ["bahn", "signal", "fracht", "bahnhof"],
            "zh": ["铁路", "信号", "货物", "车站"], "ar": ["سكة", "إشارة", "شحنة", "محطة"]},
}

# Two sentence frames per language and paragraph; variants combine them deterministically.
FRAMES = {
    "en": {
        "title": "{w0} and {w1}: a practical {w2} guide",
        "p1": [
            "This guide explains how {w0} and {w1} affect {w2} in a {w3} workflow. Check the {w2} record and note the {w0} result before the next step.",
            "A practical overview of {w0}, {w1} and {w2}: review the {w3} checklist, record the {w1} value and verify the {w0} outcome after each run.",
        ],
        "p2": [
            "During a {w0} review, compare the {w1} value with the {w3} limit. Keep the {w2} log clear and repeat the {w1} test after each change.",
            "Teams working with {w0} and {w2} should document every {w1} measurement and compare the {w3} result with the {w0} plan.",
        ],
        "link": ["Read more about {w0} and {w2}", "Open the {w1} and {w3} handbook"],
        "bullets": [
            ["Measure the {w1} level and record {w2}", "Review the {w3} report before {w0} approval"],
            ["Save the {w0} checklist with {w1} notes", "Confirm the {w2} value against the {w3} target"],
        ],
        "headers": ["{w0}", "{w1}"],
        "cells": [["{w0} {k}", "{m} {w3}"], ["{w1} {n}", "{k} percent"]],
        "img": "Diagram showing {w0} and {w2} with {w3} labels",
        "form_label": "{w0} name",
        "form_check": "Enable {w2} check",
        "form_button": "Save {w1}",
        "footer": "General notice: consult the current handbook and confirm every schedule with the local team.",
    },
    "ru": {
        "title": "{w0} и {w1}: практическое руководство по {w2}",
        "p1": [
            "В этом руководстве описано, как {w0} и {w1} влияют на {w2} в рабочем процессе {w3}. Проверьте запись {w2} и сохраните результат {w0} перед следующим шагом.",
            "Краткий обзор {w0}, {w1} и {w2}: просмотрите список {w3}, запишите значение {w1} и проверьте итог {w0} после каждого запуска.",
        ],
        "p2": [
            "Во время проверки {w0} сравните значение {w1} с ограничением {w3}. Ведите журнал {w2} и повторяйте тест {w1} после каждого изменения.",
            "Команда, работающая с {w0} и {w2}, должна фиксировать каждое измерение {w1} и сравнивать результат {w3} с планом {w0}.",
        ],
        "link": ["Подробнее о {w0} и {w2}", "Открыть справочник по {w1} и {w3}"],
        "bullets": [
            ["Измерьте уровень {w1} и запишите {w2}", "Проверьте отчёт {w3} перед согласованием {w0}"],
            ["Сохраните список {w0} с заметками {w1}", "Сверьте значение {w2} с целью {w3}"],
        ],
        "headers": ["{w0}", "{w1}"],
        "cells": [["{w0} {k}", "{m} {w3}"], ["{w1} {n}", "{k} процентов"]],
        "img": "Схема {w0} и {w2} с подписями {w3}",
        "form_label": "Название {w0}",
        "form_check": "Включить проверку {w2}",
        "form_button": "Сохранить {w1}",
        "footer": "Общее примечание: сверяйтесь с актуальным справочником и подтверждайте каждый график с местной командой.",
    },
    "de": {
        "title": "{w0} und {w1}: ein praktischer Leitfaden für {w2}",
        "p1": [
            "Dieser Leitfaden erklärt, wie {w0} und {w1} den Bereich {w2} im Ablauf {w3} beeinflussen. Prüfen Sie den Eintrag {w2} und notieren Sie das Ergebnis {w0} vor dem nächsten Schritt.",
            "Ein Überblick über {w0}, {w1} und {w2}: lesen Sie die Liste {w3}, erfassen Sie den Wert {w1} und kontrollieren Sie das Ergebnis {w0} nach jedem Lauf.",
        ],
        "p2": [
            "Bei einer Prüfung von {w0} vergleichen Sie den Wert {w1} mit der Grenze {w3}. Führen Sie das Protokoll {w2} sauber und wiederholen Sie den Test {w1} nach jeder Änderung.",
            "Teams mit {w0} und {w2} sollten jede Messung {w1} dokumentieren und das Ergebnis {w3} mit dem Plan {w0} vergleichen.",
        ],
        "link": ["Mehr über {w0} und {w2} lesen", "Das Handbuch zu {w1} und {w3} öffnen"],
        "bullets": [
            ["Messen Sie den {w1} Pegel und erfassen Sie {w2}", "Prüfen Sie den Bericht {w3} vor der Freigabe {w0}"],
            ["Speichern Sie die Liste {w0} mit Notizen {w1}", "Vergleichen Sie den Wert {w2} mit dem Ziel {w3}"],
        ],
        "headers": ["{w0}", "{w1}"],
        "cells": [["{w0} {k}", "{m} {w3}"], ["{w1} {n}", "{k} Prozent"]],
        "img": "Grafik zu {w0} und {w2} mit Beschriftung {w3}",
        "form_label": "Name für {w0}",
        "form_check": "Prüfung {w2} aktivieren",
        "form_button": "{w1} speichern",
        "footer": "Allgemeiner Hinweis: Prüfen Sie das aktuelle Handbuch und bestätigen Sie jeden Zeitplan mit dem lokalen Team.",
    },
    "zh": {
        "title": "{w0} 与 {w1}: {w2} 实用指南",
        "p1": [
            "本指南说明 {w0} 和 {w1} 如何影响 {w2} 与 {w3} 流程。请检查 {w2} 记录并在下一步之前保存 {w0} 结果。",
            "关于 {w0} 和 {w1} 的概览：查看 {w3} 清单，记录 {w1} 数值，并在每次运行后确认 {w0} 结果。",
        ],
        "p2": [
            "检查 {w0} 时，请比较 {w1} 数值与 {w3} 限制。保持 {w2} 日志清晰，并在每次修改后重复 {w1} 测试。",
            "使用 {w0} 和 {w2} 的团队应记录每次 {w1} 测量，并将 {w3} 结果与 {w0} 计划进行比较。",
        ],
        "link": ["了解 {w0} 与 {w2} 的更多内容", "打开 {w1} 与 {w3} 手册"],
        "bullets": [
            ["测量 {w1} 水平并记录 {w2}", "在 {w0} 批准前检查 {w3} 报告"],
            ["保存 {w0} 清单与 {w1} 备注", "对照 {w3} 目标确认 {w2} 数值"],
        ],
        "headers": ["{w0}", "{w1}"],
        "cells": [["{w0} {k}", "{m} {w3}"], ["{w1} {n}", "{k} 百分比"]],
        "img": "{w0} 与 {w2} 示意图，带有 {w3} 标签",
        "form_label": "{w0} 名称",
        "form_check": "启用 {w2} 检查",
        "form_button": "保存 {w1}",
        "footer": "通用说明：请查阅最新手册，并与本地团队确认每个时间安排。",
    },
    "ar": {
        "title": "{w0} و{w1}: دليل عملي عن {w2}",
        "p1": [
            "يشرح هذا الدليل كيف يؤثر {w0} و{w1} على {w2} في إجراء {w3}. تحقق من سجل {w2} ودون نتيجة {w0} قبل الخطوة التالية.",
            "نظرة عملية على {w0} و{w1} و{w2}: راجع قائمة {w3} وسجل قيمة {w1} وتأكد من نتيجة {w0} بعد كل تشغيل.",
        ],
        "p2": [
            "أثناء مراجعة {w0} قارن قيمة {w1} مع حد {w3}. حافظ على وضوح سجل {w2} وكرر اختبار {w1} بعد كل تغيير.",
            "على الفرق التي تستخدم {w0} و{w2} توثيق كل قياس {w1} ومقارنة نتيجة {w3} مع خطة {w0}.",
        ],
        "link": ["اقرأ المزيد عن {w0} و{w2}", "افتح دليل {w1} و{w3}"],
        "bullets": [
            ["قس مستوى {w1} وسجل {w2}", "راجع تقرير {w3} قبل اعتماد {w0}"],
            ["احفظ قائمة {w0} مع ملاحظات {w1}", "طابق قيمة {w2} مع هدف {w3}"],
        ],
        "headers": ["{w0}", "{w1}"],
        "cells": [["{w0} {k}", "{m} {w3}"], ["{w1} {n}", "{k} بالمئة"]],
        "img": "رسم يوضح {w0} و{w2} مع تسميات {w3}",
        "form_label": "اسم {w0}",
        "form_check": "تمكين فحص {w2}",
        "form_button": "حفظ {w1}",
        "footer": "ملاحظة عامة: راجع الدليل الحالي وأكد كل جدول زمني مع الفريق المحلي.",
    },
}


def topic_num(topic: str) -> int:
    return int(topic[1:])


def make_fields(topic: str, lang: str, variant: int) -> dict:
    t = TOPICS[topic]
    w = t[lang]
    f = FRAMES[lang]
    k = 10 + (topic_num(topic) * 7 + variant * 3) % 80
    m = 2 + (topic_num(topic) + variant) % 9
    n = 3 + (topic_num(topic) * 2 + variant) % 7
    fmt = lambda s: s.format(w0=w[0], w1=w[1], w2=w[2], w3=w[3], k=k, m=m, n=n)
    e = t["en"]
    fields = {
        "title": fmt(f["title"]),
        "p1": fmt(f["p1"][variant % 2]),
        "p2": fmt(f["p2"][(variant // 2) % 2]),
        "link": fmt(f["link"][variant % 2]),
        "bullets": [fmt(x) for x in f["bullets"][variant % 2]],
        "table_headers": [fmt(x) for x in f["headers"]],
        "table_rows": [[fmt(c) for c in row] for row in f["cells"]],
        "img_alt": fmt(f["img"]),
        "form_label": fmt(f["form_label"]),
        "form_check": fmt(f["form_check"]),
        "form_button": fmt(f["form_button"]),
        "footer": f["footer"],
        # Code and math views: localized comment words plus English identifiers.
        "code": (
            f"// {w[0]} {w[1]} {w[2]} {w[3]}\n"
            f"fn {e[0]}_{e[1]}_check(value: u32) -> u32 {{\n"
            f"    let {e[2]} = value + {k};\n"
            f"    if {e[2]} > {m} {{ return {e[2]}; }}\n"
            f"    {e[3]} // variant {variant}\n}}"
        ),
        "math": f"result_{topic_num(topic)} = {k} * {e[0]} + {m} /* {w[2]} {w[3]} */",
    }
    fields["textview"] = fields["p1"] + " " + fields["p2"]
    return fields


def cluster_id(topic: str, lang: str) -> str:
    return f"{topic}-{lang}"


def page_html(lang: str, variant: int, topics: list[str]) -> str:
    parts = [
        "<!doctype html><html lang='%s' dir='%s'><head><meta charset='utf-8'>"
        "<title>Gorca corpus %s v%d</title>"
        "<style>body{font-family:sans-serif;font-size:14px;margin:8px;}"
        "article{margin-bottom:12px;border-bottom:1px solid #ccc;padding-bottom:6px;}"
        "table{border-collapse:collapse}td,th{border:1px solid #999;padding:2px 6px}"
        "</style></head><body>"
        % (lang, "rtl" if lang == "ar" else "ltr", lang, variant)
    ]
    gif = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="
    for topic in topics:
        cid = cluster_id(topic, lang)
        f = make_fields(topic, lang, variant)
        b = [html.escape(x) for x in f["bullets"]]
        rows = "".join(
            "<tr>" + "".join(f"<td>{html.escape(c)}</td>" for c in row) + "</tr>"
            for row in f["table_rows"]
        )
        parts.append(
            f"<article aria-label='cluster={cid}'>"
            f"<div class='cm'>cluster={cid}</div>"
            f"<h1>{html.escape(f['title'])}</h1>"
            f"<p>{html.escape(f['p1'])}</p>"
            f"<p>{html.escape(f['p2'])}</p>"
            f"<p><a href='#x'>{html.escape(f['link'])}</a></p>"
            f"<ul><li>{b[0]}</li><li>{b[1]}</li></ul>"
            f"<table><thead><tr><th>{html.escape(f['table_headers'][0])}</th>"
            f"<th>{html.escape(f['table_headers'][1])}</th></tr></thead>"
            f"<tbody>{rows}</tbody></table>"
            f"<img alt=\"{html.escape(f['img_alt'])}\" width='120' height='50' src='{gif}'>"
            f"<img width='70' height='40' src='{gif}'>"
            f"<div role='code'>{html.escape(f['code'])}</div>"
            f"<div role='math'>{html.escape(f['math'])}</div>"
            f"<form><label for='n-{cid}'>{html.escape(f['form_label'])}</label>"
            f"<input id='n-{cid}' type='text'>"
            f"<input id='c-{cid}' type='checkbox'>"
            f"<label for='c-{cid}'>{html.escape(f['form_check'])}</label>"
            f"<button type='button'>{html.escape(f['form_button'])}</button></form>"
            f"<p>{html.escape(f['footer'])}</p>"
            f"</article>"
        )
    parts.append("</body></html>")
    return "".join(parts)


# --------------------------------------------------------------------------- source runs

def run_private(source: str, kind: str, lang: str, *extra: str) -> dict:
    cmd = [
        "bash", str(PRIVATE), "--display", "--quiet", "--",
        "/usr/bin/python3", str(EXTRACT), "--kind", kind, "--source", source,
        "--lang", lang, *extra,
    ]
    env = dict(os.environ)
    # The private session inherits only PATH and toolchain vars; make sure the workdir path is
    # passed as an argument (absolute) and no ambient display/X vars leak.
    r = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=180)
    if r.returncode != 0 or not r.stdout.strip().startswith("{"):
        raise RuntimeError(
            f"extraction failed for {source}: rc={r.returncode} stderr={r.stderr[-800:]} "
            f"stdout={r.stdout[:200]}"
        )
    return json.loads(r.stdout.splitlines()[0])


def extract_all(workdir: Path, sources: list[str]) -> dict[str, dict]:
    workdir.mkdir(parents=True, exist_ok=True)
    pages = workdir / "pages"
    gtkdata = workdir / "gtk"
    pages.mkdir(exist_ok=True)
    gtkdata.mkdir(exist_ok=True)
    raw: dict[str, dict] = {}

    jobs = []
    if "chromium" in sources:
        for lang in LANGUAGES:
            p = pages / f"chromium-{lang}.html"
            p.write_text(page_html(lang, 0, ALL_TOPICS), encoding="utf-8")
            jobs.append((f"chromium-{lang}", "chromium", lang,
                         ["--url", f"file://{p}", "--title", f"Gorca corpus {lang}"]))
    if "firefox" in sources:
        for lang in ("en", "ru"):
            p = pages / f"firefox-{lang}.html"
            p.write_text(page_html(lang, 1, ALL_TOPICS), encoding="utf-8")
            jobs.append((f"firefox-{lang}", "firefox", lang,
                         ["--url", f"file://{p}", "--title", f"Gorca corpus {lang}"]))
    if "gtk4" in sources:
        for lang in ("en", "ru"):
            data = {"lang": lang, "docs": [
                {"cluster": cluster_id(t, lang), "fields": make_fields(t, lang, 2)}
                for t in ALL_TOPICS
            ]}
            p = gtkdata / f"gtk4-{lang}.json"
            p.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
            jobs.append((f"gtk4-{lang}", "gtk", lang,
                         ["--toolkit", "4", "--data", str(p), "--title", "Gorca Corpus"]))
    if "gtk3" in sources:
        for lang in ("de", "zh"):
            data = {"lang": lang, "docs": [
                {"cluster": cluster_id(t, lang), "fields": make_fields(t, lang, 3)}
                for t in ALL_TOPICS
            ]}
            p = gtkdata / f"gtk3-{lang}.json"
            p.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
            jobs.append((f"gtk3-{lang}", "gtk", lang,
                         ["--toolkit", "3", "--data", str(p), "--title", "Gorca Corpus"]))
    if "harness" in sources:
        jobs.append(("accesskit-dualapp", "dualapp", "en", ["--scenario", "form"]))
        jobs.append(("fakeapp-review", "fakeapp", "en", ["--scenario", "review"]))

    def one(job):
        name, kind, lang, extra = job
        return name, run_private(name, kind, lang, *extra)

    # Three isolated sessions at a time; each has its own display, buses and temp dir.
    with ThreadPoolExecutor(max_workers=3) as ex:
        for name, data in ex.map(one, jobs):
            raw[name] = data
            print(f"extracted {name}: {len(data['nodes'])} raw nodes", file=sys.stderr)
    return raw


# --------------------------------------------------------------------------- AT-SPI -> SemRole

# Raw AtspiRole numbers -> SemRole codes, mirroring crates/gorca-sem-atspi/src/roles.rs
# (`engine_role`, at-spi2-core 2.56 raw values).
RAW_ROLE_MAP = {
    0: None, 67: None, 70: None,
    1: 81, 29: 81, 116: 81,
    2: 2, 101: 2, 102: 2,
    3: 1, 4: 1, 18: 1, 21: 1, 24: 1, 25: 1, 30: 1, 36: 1, 46: 1, 49: 1, 53: 1, 68: 1, 71: 1,
    72: 1, 76: 1, 84: 1, 86: 1, 100: 1, 104: 1,
    5: None, 13: None, 74: None,
    6: 29, 26: 29, 27: 29, 80: 29,
    7: 11, 8: 43,
    9: 27, 12: 27, 17: 27, 22: 27, 99: 27, 106: 27, 107: 27,
    10: 13, 57: 13,
    11: 14,
    14: 79, 23: 79, 69: 79, 89: 79,
    15: 61, 51: 61, 114: 61,
    16: 19, 19: 19,
    20: 1, 39: 1, 85: 1,
    28: 88,
    31: 32, 32: 34,
    33: 40, 41: 40,
    34: 41, 35: 42, 59: 42,
    37: 65, 38: 67,
    40: 71, 42: 50,
    43: 8, 62: 8, 129: 8,
    44: 51, 45: 44,
    47: 56, 58: 56,
    48: 57, 50: 60, 52: 62, 54: 63, 55: 66, 56: 10, 60: 78,
    61: 70, 77: 70, 79: 70,
    63: 73, 64: 74, 65: 75, 66: 76, 73: 49,
    75: 4, 78: 4, 81: 9,
    82: 20, 92: 20, 93: 20, 94: 20, 96: 20,
    83: 28, 87: 24, 88: 31, 90: 54, 91: 77, 95: 21, 97: 82, 98: 33,
    103: 45, 105: 7, 108: 17, 123: 17, 109: 5, 110: 53, 111: 35, 112: 38,
    113: 39, 117: 39, 118: 39, 115: 72, 119: 91, 120: 92, 121: 86, 122: 69,
    124: 47, 125: 18, 126: 30, 127: 37, 128: 83, 130: 64,
}

# ARIA token -> SemRole code (crates/gorca-sem-atspi/src/roles.rs token_kind).
TOKEN_MAP = {
    "alert": 2, "alertdialog": 3, "application": 4, "article": 5, "banner": 6,
    "blockquote": 7, "button": 8, "caption": 9, "cell": 10, "checkbox": 11, "code": 12,
    "columnheader": 13, "combobox": 14, "comment": 82, "complementary": 15,
    "contentinfo": 16, "definition": 17, "deletion": 18, "dialog": 19, "directory": 32,
    "document": 20, "emphasis": 89, "feed": 22, "figure": 23, "form": 24, "generic": 1,
    "grid": 25, "gridcell": 26, "group": 27, "heading": 28, "img": 29, "image": 29,
    "insertion": 30, "link": 31, "list": 32, "listbox": 33, "listitem": 34, "log": 35,
    "main": 36, "mark": 37, "marquee": 38, "math": 39, "menu": 40, "menubar": 41,
    "menuitem": 42, "menuitemcheckbox": 43, "menuitemradio": 44, "meter": 45,
    "navigation": 46, "none": 93, "presentation": 93, "note": 47, "option": 48,
    "paragraph": 49, "progressbar": 50, "radio": 51, "radiogroup": 52, "region": 53,
    "row": 54, "rowgroup": 55, "rowheader": 56, "scrollbar": 57, "search": 58,
    "searchbox": 59, "separator": 60, "slider": 61, "spinbutton": 62, "status": 63,
    "strong": 90, "subscript": 91, "suggestion": 83, "superscript": 92, "switch": 64,
    "tab": 65, "table": 66, "tablist": 67, "tabpanel": 68, "term": 69, "textbox": 70,
    "time": 87, "timer": 72, "toolbar": 73, "tooltip": 74, "tree": 75, "treegrid": 76,
    "treeitem": 77,
}

ROLE_NAMES = {
    0: "unknown", 1: "generic", 2: "alert", 8: "button", 10: "cell", 11: "checkbox",
    12: "code", 13: "columnheader", 14: "combobox", 17: "definition", 20: "document",
    21: "document-web", 23: "figure", 24: "form", 28: "heading", 29: "img", 31: "link",
    32: "list", 34: "listitem", 39: "math", 47: "note", 49: "paragraph", 51: "radio",
    53: "region", 54: "row", 56: "rowheader", 63: "status", 64: "switch", 66: "table",
    69: "term", 70: "textbox", 71: "passwordbox", 78: "terminal", 79: "window",
    81: "statictext",
}

STRUCT_BITS = {
    "showing": 0, "visible": 1, "defunct": 2, "focusable": 3, "focused": 4, "multiline": 5,
    "active": 6,
}
SEM_BITS = {
    "required": 0, "read-only": 1, "busy": 2, "modal": 3, "multi-selectable": 4,
    "multiline": 5, "visited": 6, "focusable": 7, "editable": 8, "has-details": 9,
    "has-error-message": 10, "active-descendant": 11, "atomic": 12, "synthetic": 15,
}

SECRET_PATTERNS = [
    re.compile(r"-----BEGIN [A-Z ]*(PRIVATE|RSA|EC|OPENSSH)", re.I),
    re.compile(r"CANARY[-_ ]?(SECRET|PASSWORD)", re.I),
    re.compile(r"\b(password|passwd|pwd)\s*[:=]\s*\S+", re.I),
    re.compile(r"\bapi[_-]?key\s*[:=]\s*\S+", re.I),
    re.compile(r"\bsecret\s*[:=]\s*\S+", re.I),
    re.compile(r"\btoken\s*[:=]\s*\S+", re.I),
    re.compile(r"\bsk-[A-Za-z0-9]{8,}"),
    re.compile(r"\bAKIA[0-9A-Z]{12,}"),
]


def secret_hit(*values: str | None):
    for v in values:
        if v and any(p.search(v) for p in SECRET_PATTERNS):
            return True
    return False


def resolve_role(raw: dict) -> tuple[int, bool]:
    raw_num = raw.get("raw_role")
    engine = RAW_ROLE_MAP.get(raw_num, None)
    if engine is None:
        engine = 0
    attrs = raw.get("attrs") or {}
    tokens = (attrs.get("xml-roles") or "").strip().lower().split()
    token = None
    for t in tokens:
        if t in TOKEN_MAP:
            token = TOKEN_MAP[t]
            break
    if token is None:
        return engine, False
    # Mirror resolve_role: secret and document-web keep the engine role; presentation/generic
    # only win under their conditions (simplified: generic never downgrades a semantic engine).
    if engine == 71 or engine == 21:
        return engine, False
    if token == 93:  # presentation
        if engine in (1, 81):  # generic/static may become presentation
            return token, True
        return engine, False
    if token == 1 and engine not in (1, 0):
        return engine, False
    return token, True


def flags_from_states(states: list[str], attrs: dict, role_authored: bool) -> tuple[int, int, bool]:
    struct_val = 0
    sem_val = 0
    struct_known = True
    for s in states:
        if s in STRUCT_BITS:
            struct_val |= 1 << STRUCT_BITS[s]
        if s in SEM_BITS:
            sem_val |= 1 << SEM_BITS[s]
    display = (attrs.get("display") or "").lower()
    if display.startswith("block") or display.startswith("list-item") or display.startswith("table") or display.startswith("math") or display == "flex":
        sem_val |= 1 << 19
    elif display.startswith("inline"):
        sem_val |= 1 << 20
    if role_authored:
        sem_val |= 1 << 16
    return struct_val, sem_val, struct_known


def packed_flags(struct_flags: int, struct_known: bool, sem_flags: int) -> int:
    out = struct_flags & 0x7F
    if struct_known:
        out |= 1 << 7
    mapping = [(0, 8), (1, 9), (2, 10), (3, 11), (8, 12), (6, 13), (10, 14), (15, 15)]
    for src, dst in mapping:
        if sem_flags & (1 << src):
            out |= 1 << dst
    return out


def clean_text(value: str | None) -> str:
    if not value:
        return ""
    value = value.replace("￼", " ")
    value = re.sub(r"\s+", " ", value).strip()
    return value


def clean_name_desc(name: str | None, desc: str | None, attrs: dict) -> tuple[str, str]:
    name = (name or "").strip()
    desc = (desc or "").strip()
    # Chromium/Firefox placeholder alt for an image with no author description.
    roledesc = (attrs.get("roledescription") or "").lower()
    if roledesc.startswith("unlabeled image") or name.startswith("To get missing image descriptions"):
        return "", ""
    if name and name.lower() in ("image", "picture"):
        return "", ""
    return name, desc


CONTENT_ROLES = {
    28: "heading", 49: "paragraph", 81: "static", 9: "caption", 31: "link", 34: "listitem",
    10: "cell", 13: "columnheader", 56: "rowheader", 47: "note", 7: "blockquote",
    69: "term", 17: "definition", 5: "article",
}
DEDUPE_PARENTS = {28, 49, 31, 34, 10, 13, 56, 8, 11, 51, 14, 47, 7, 12, 39, 81, 9}


def select_nodes(raw_nodes: list[dict], source: str) -> tuple[list[dict], dict]:
    """Map raw AT-SPI nodes to corpus candidates and return (selected, privacy stats)."""
    stats = {"raw_nodes": len(raw_nodes), "dropped_secret": 0, "stripped_editable_text": 0,
             "dropped_defunct": 0, "dropped_empty": 0, "selected": 0, "roles": {}}
    by_id = {n["id"]: n for n in raw_nodes}
    selected: list[dict] = []
    for raw in raw_nodes:
        states = set(raw.get("states") or [])
        if "defunct" in states:
            stats["dropped_defunct"] += 1
            continue
        attrs = raw.get("attrs") or {}
        role, authored = resolve_role(raw)
        struct_flags, sem_flags, struct_known = flags_from_states(list(states), attrs, authored)
        name, desc = clean_name_desc(raw.get("name"), raw.get("desc"), attrs)
        text = clean_text(raw.get("text"))
        raw_bounds = raw.get("bounds")
        bounds = None
        if (isinstance(raw_bounds, list) and len(raw_bounds) == 4
                and not any(abs(int(x)) > 30000 for x in raw_bounds)):
            bounds = [int(x) for x in raw_bounds]
        cluster = raw.get("cluster")
        if not cluster and source in ("accesskit-dualapp", "fakeapp-review"):
            cluster = "aux-" + source
        if not cluster:
            continue
        # Drop cluster marker nodes (container aria-label / marker paragraph) from the corpus.
        marker_re = re.compile(r"cluster=[a-z0-9]+-[a-z]{2}")
        if (name and marker_re.fullmatch(name.strip())) or (
                text and marker_re.fullmatch(text.strip())) or (
                clean_text(raw.get("name")) and marker_re.fullmatch(clean_text(raw.get("name")))):
            stats["dropped_empty"] += 1
            continue
        # Privacy fail-closed: password roles, secret marks and X-11 secret patterns.
        if role == 71 or "password" in (raw.get("role_name") or "").lower():
            stats["dropped_secret"] += 1
            continue
        if secret_hit(name, desc, text):
            stats["dropped_secret"] += 1
            continue
        editable = bool(sem_flags & (1 << 8))
        # Editable entries keep their accessible name/description (X-3), never their text.
        if editable:
            text = ""
            sem_flags |= 1 << 8
        kind = None
        role_name_kind = CONTENT_ROLES.get(role)
        if role in (12, 39):
            if not text:
                stats["dropped_empty"] += 1
                continue
            kind = "code"
        elif role == 29:
            kind = "described" if (name or desc) else "textless"
        elif role in (70,):
            if not (name or desc):
                stats["dropped_empty"] += 1
                continue
            kind = "text_rich"
        elif role in (8, 11, 51, 14, 64, 43):
            if not (name or desc):
                stats["dropped_empty"] += 1
                continue
            kind = "text_rich"
        elif role in CONTENT_ROLES:
            if role == 81 or role == 9:
                if not (name or desc or text):
                    stats["dropped_empty"] += 1
                    continue
                if name and re.fullmatch(r"[\s•·\-*]+", name) and not text:
                    stats["dropped_empty"] += 1
                    continue
                if text and re.fullmatch(r"[\s•·\-*]+", text):
                    stats["dropped_empty"] += 1
                    continue
            else:
                if not (name or desc or text):
                    stats["dropped_empty"] += 1
                    continue
            kind = "text_rich"
        else:
            continue
        # Drop the child static text of a semantic content parent when it repeats the text.
        if role in (81, 9):
            parent = by_id.get(raw.get("parent"))
            while parent is not None:
                prole, _ = resolve_role(parent)
                if prole in DEDUPE_PARENTS:
                    pname = clean_text(parent.get("name"))
                    ptext = clean_text(parent.get("text"))
                    ctext = clean_text(text or name)
                    if ctext and (ctext == pname or ctext == ptext or (ptext and ctext in ptext)
                                  or (pname and ctext in pname)):
                        break
                    parent = by_id.get(parent.get("parent"))
                else:
                    parent = by_id.get(parent.get("parent"))
            else:
                parent = None
            if parent is not None and (clean_text(text or name) in (
                    clean_text(parent.get("text")) + " " + clean_text(parent.get("name")))):
                stats["dropped_empty"] += 1
                continue
        # Editable descendants: drop text content fail-closed (policy also excludes X-3).
        p = by_id.get(raw.get("parent"))
        editable_anc = False
        while p is not None:
            pst = set(p.get("states") or [])
            if "editable" in pst:
                editable_anc = True
                break
            p = by_id.get(p.get("parent"))
        if editable_anc and not editable:
            text = ""
            name = ""
            desc = ""
            stats["stripped_editable_text"] += 1
        packed = packed_flags(struct_flags, struct_known, sem_flags)
        stats["roles"][str(role)] = stats["roles"].get(str(role), 0) + 1
        selected.append({
            "raw_id": raw["id"],
            "raw": raw,
            "role": role,
            "role_name": ROLE_NAMES.get(role, str(role)),
            "flags": packed,
            "struct_flags": struct_flags,
            "sem_flags": sem_flags,
            "struct_known": struct_known,
            "depth_raw": raw.get("depth", 0),
            "bounds": bounds,
            "name": name,
            "desc": desc,
            "text": text,
            "cluster": cluster,
            "kind": kind,
            "editable": editable or editable_anc,
        })
    stats["selected"] = len(selected)
    return selected, stats


def build_tree(selected: list[dict], raw_nodes: list[dict]) -> tuple[list[dict], dict[int, dict]]:
    """Return fixture nodes in preorder (raw ancestors + selected) and selected by raw id."""
    by_id = {n["id"]: n for n in raw_nodes}
    sel_by_id = {s["raw_id"]: s for s in selected}
    include: set[int] = set()
    for s in selected:
        nid = s["raw_id"]
        while nid is not None and nid not in include:
            include.add(nid)
            parent = by_id.get(nid, {}).get("parent")
            nid = parent
    # Keep original preorder and remap parents to nearest included ancestor.
    included_ids = [n["id"] for n in raw_nodes if n["id"] in include]
    id_to_new = {old: i for i, old in enumerate(included_ids)}
    fixture_nodes = []
    for old in included_ids:
        raw = by_id[old]
        s = sel_by_id.get(old)
        if s is not None:
            role = s["role"]
            name, desc, text = s["name"], s["desc"], s["text"]
            sem_flags, struct_flags, struct_known = s["sem_flags"], s["struct_flags"], s["struct_known"]
            bounds = s["bounds"]
        else:
            role, _ = resolve_role(raw)
            states = set(raw.get("states") or [])
            attrs = raw.get("attrs") or {}
            sf, semf, sk = flags_from_states(list(states), attrs, False)
            name, desc = clean_name_desc(raw.get("name"), raw.get("desc"), attrs)
            text = clean_text(raw.get("text"))
            if role == 71 or secret_hit(name, desc, text):
                name = desc = text = ""
                sem_flags = semf | (1 << 21)
            sem_flags, struct_flags, struct_known = semf, sf, sk
            rb = raw.get("bounds")
            bounds = None
            if (isinstance(rb, list) and len(rb) == 4
                    and not any(abs(int(x)) > 30000 for x in rb)):
                bounds = [int(x) for x in rb]
        parent_old = raw.get("parent")
        parent_new = None
        while parent_old is not None:
            if parent_old in id_to_new:
                parent_new = id_to_new[parent_old]
                break
            parent_old = by_id.get(parent_old, {}).get("parent")
        node = {
            "id": id_to_new[old],
            "parent": parent_new,
            "role": role,
            "name": name or None,
            "description": desc or None,
            "text": text or None,
            "bounds": bounds,
            "secret": bool(sem_flags & (1 << 21)),
            "sem_flags": sem_flags,
            "struct_flags": struct_flags,
            "struct_known": struct_known,
        }
        fixture_nodes.append(node)
    if fixture_nodes:
        # Ensure exactly one root (first parentless node in preorder).
        roots = [n for n in fixture_nodes if n["parent"] is None]
        if len(roots) > 1:
            for n in fixture_nodes:
                if n["parent"] is None and n["id"] != 0:
                    n["parent"] = 0
    return fixture_nodes, sel_by_id


def source_meta(source: str) -> dict:
    if source.startswith("chromium"):
        return {"app": "chromium.desktop", "toolkit": "blink"}
    if source.startswith("firefox"):
        return {"app": "firefox-esr.desktop", "toolkit": "gecko"}
    if source.startswith("gtk4"):
        return {"app": "gorca-corpus-gtk4", "toolkit": "gtk4"}
    if source.startswith("gtk3"):
        return {"app": "gorca-corpus-gtk3", "toolkit": "gtk3"}
    if source.startswith("accesskit"):
        return {"app": "gorca-accesskit-dualapp", "toolkit": "gtk"}
    return {"app": "gorca-fakeapp", "toolkit": "gtk"}


def run_tool(cmd: list[str]) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, timeout=180)


def build_corpus(workdir: Path, out_dir: Path, raw: dict[str, dict]) -> dict:
    out_dir.mkdir(parents=True, exist_ok=True)
    fixtures_dir = out_dir / "fixtures"
    graph_dir = out_dir / "graph"
    content_dir = out_dir / "content"
    raw_dir = out_dir / "raw"
    for d in (fixtures_dir, graph_dir, content_dir, raw_dir):
        d.mkdir(exist_ok=True)
    state_dir = out_dir / "state"
    state_dir.mkdir(exist_ok=True)
    nodes_out = []
    privacy_sources = {}
    mask_checks = {}
    sys.path.insert(0, str(ROOT / "tools/research/representation"))
    import backend_reference as br  # noqa: E402

    import importlib.util
    spec = importlib.util.spec_from_file_location(
        "train_weights_v2_mod", str(ROOT / "tools/research/weights/train_weights_v2.py"))
    tw2 = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(tw2)
    for source, payload in sorted(raw.items()):
        raw_nodes = payload["nodes"]
        lang = payload.get("lang", "en")
        selected, pstats = select_nodes(raw_nodes, source)
        privacy_sources[source] = pstats
        fixture_nodes, sel_by_id = build_tree(selected, raw_nodes)
        meta = source_meta(source)
        fixture = {
            "scope": "doc:1",
            "revision": 1,
            "epoch": 0,
            "meta": meta,
            "nodes": fixture_nodes,
        }
        fx_path = fixtures_dir / f"{source}.json"
        fx_path.write_text(json.dumps(fixture, ensure_ascii=False, indent=1), encoding="utf-8")
        (raw_dir / f"{source}.json").write_text(json.dumps(payload, ensure_ascii=False),
                                                encoding="utf-8")
        if not selected:
            continue
        # gorca debug graph-export: authoritative NodeFeatures for the fixture tree.
        graph_path = graph_dir / f"{source}.jsonl"
        r = run_tool(["bash", str(PRIVATE), "--no-display", "--quiet", "--",
                      str(GORCA_BIN), "debug", "graph-export", "--fixture", str(fx_path),
                      "--state-dir", str(state_dir), "--out", str(graph_path)])
        if r.returncode != 0:
            raise RuntimeError(f"graph-export failed for {source}: {r.stderr[-600:]}")
        # gorca debug content-export: Rust view masks for the same fixture.
        content_path = content_dir / f"{source}.jsonl"
        r = run_tool(["bash", str(PRIVATE), "--no-display", "--quiet", "--",
                      str(GORCA_BIN), "debug", "content-export", "--fixture", str(fx_path),
                      "--include-eval", "--out", str(content_path)])
        if r.returncode != 0:
            raise RuntimeError(f"content-export failed for {source}: {r.stderr[-600:]}")
        graph_rows = [json.loads(l) for l in graph_path.read_text().splitlines() if l.strip()]
        graph_nodes = [row for row in graph_rows if row.get("kind") == "node"]
        if len(graph_nodes) != len(fixture_nodes):
            raise RuntimeError(f"{source}: graph nodes {len(graph_nodes)} != fixture {len(fixture_nodes)}")
        content_rows = [json.loads(l) for l in content_path.read_text().splitlines() if l.strip()]
        content_nodes = [row for row in content_rows if row.get("kind") == "node"]
        content_by_i = {row["i"]: row for row in content_nodes}
        # Python mirror encode to validate Rust masks.
        mismatches = 0
        # Recompute raw-id to fixture index mapping using raw_nodes order.
        raw_by_id = {n["id"]: n for n in raw_nodes}
        included_old = []
        include_set = set()
        for s in selected:
            nid = s["raw_id"]
            while nid is not None and nid not in include_set:
                include_set.add(nid)
                nid = raw_by_id.get(nid, {}).get("parent")
        included_old = [n["id"] for n in raw_nodes if n["id"] in include_set]
        old_to_new = {old: i for i, old in enumerate(included_old)}
        for s in selected:
            new_i = old_to_new[s["raw_id"]]
            gn = graph_nodes[new_i]
            cn = content_by_i.get(new_i, {})
            # NodeFeatures from gorca become the corpus features.
            s["app_class"] = int(gn.get("app_class", 0))
            s["flags"] = int(gn.get("flags", s["flags"]))
            s["depth"] = int(gn.get("depth", s["depth_raw"]))
            s["children"] = int(gn.get("child_count", 0))
            s["bounds"] = gn.get("bounds") if "bounds" in gn else s["bounds"]
            s["toolkit"] = int(gn.get("toolkit", 0))
            s["gorca_role"] = int(gn.get("role", s["role"]))
            # Validate Python encode mask vs Rust content-export view_mask.
            cand = {
                "role": s["gorca_role"], "flags": s["flags"], "depth": s["depth"],
                "children": s["children"], "app_class": s["app_class"],
                "bounds": s["bounds"], "name": s["name"], "desc": s["desc"],
                "text": s["text"], "code": s["text"] if s["gorca_role"] in (12, 39) else None,
                "editable": bool(s["flags"] & (1 << 12)),
                "terminal": s["gorca_role"] == 78,
            }
            # Ancestor privacy marks from the fixture tree (matches content-export logic).
            anc_edit = False
            in_pw = False
            pi = fixture_nodes[new_i].get("parent")
            steps = 0
            while pi is not None and steps < 256:
                pn = fixture_nodes[pi]
                if pn.get("role") == 71:
                    in_pw = True
                if pn.get("sem_flags", 0) & (1 << 8):
                    anc_edit = True
                pi = pn.get("parent")
                steps += 1
            cand["editable_ancestor"] = anc_edit
            cand["inside_password"] = in_pw
            mask = tw2.candidate_mask(cand)
            rust_mask = int(cn.get("view_mask", 0))
            if mask != rust_mask:
                mismatches += 1
            s["mask_py"] = mask
            s["mask_rust"] = rust_mask
            s["editable_ancestor"] = bool(anc_edit)
            s["inside_password"] = bool(in_pw)
            s["content_row"] = {"view_mask": rust_mask, "role": cn.get("role"),
                                "depth": cn.get("depth")}
            topic = s["cluster"].split("-")[0] if "-" in s["cluster"] else s["cluster"]
            split = ("fit" if topic in FIT_TOPICS else "val" if topic in VAL_TOPICS
                     else "heldout" if topic in HELDOUT_TOPICS else "aux")
            nodes_out.append({
                "id": f"{source}:{s['raw_id']}",
                "raw_id": s["raw_id"],
                "source": source,
                "topic": topic,
                "lang": lang if topic in ALL_TOPICS else "en",
                "cluster": s["cluster"],
                "split": split,
                "kind": s["kind"],
                "role": s["gorca_role"],
                "role_name": s["role_name"],
                "flags": s["flags"],
                "depth": s["depth"],
                "children": s["children"],
                "bounds": s["bounds"],
                "app_class": s["app_class"],
                "toolkit": s["toolkit"],
                "name": s["name"] or None,
                "desc": s["desc"] or None,
                "text": s["text"] or None,
                "code": (s["text"] or None) if s["gorca_role"] in (12, 39) else None,
                "mask_py": s["mask_py"],
                "mask_rust": s["mask_rust"],
                "editable_ancestor": s.get("editable_ancestor", False),
                "inside_password": s.get("inside_password", False),
                "secret": False,
            })
        mask_checks[source] = {"checked": len(selected), "mismatches": mismatches}
        print(f"built {source}: {len(selected)} selected nodes, mask mismatches {mismatches}",
              file=sys.stderr)

    # Privacy scan: no secret pattern or canary string may survive in corpus fields.
    hits = []
    for n in nodes_out:
        if secret_hit(n.get("name"), n.get("desc"), n.get("text"), n.get("code")):
            hits.append(n["id"])
    if hits:
        raise RuntimeError(f"privacy scan found secret-like content in {hits[:5]}")
    corpus = {
        "schema": "gorca.training.corpus.v1",
        "corpus_id": "gorca.local.real-apps.multilingual.v1",
        "description": (
            "Synthetic multilingual scenario documents rendered and read back through local "
            "Chromium, Firefox ESR, GTK4, GTK3, AccessKit dual_app and fakeapp in isolated "
            "private sessions; multi-view features extracted through gorca graph/content export."
        ),
        "languages": LANGUAGES,
        "topics": {"fit": FIT_TOPICS, "val": VAL_TOPICS, "heldout": HELDOUT_TOPICS},
        "nodes": nodes_out,
        "privacy": {"sources": privacy_sources, "mask_checks": mask_checks,
                    "corpus_secret_hits": 0},
    }
    corpus_bytes = json.dumps(corpus, ensure_ascii=False, sort_keys=True).encode("utf-8")
    corpus["corpus_sha256"] = hashlib.sha256(corpus_bytes).hexdigest()
    (out_dir / "corpus.json").write_text(
        json.dumps(corpus, ensure_ascii=False, indent=1), encoding="utf-8")
    (out_dir / "privacy_report.json").write_text(
        json.dumps(corpus["privacy"], ensure_ascii=False, indent=2), encoding="utf-8")
    return corpus


def run_canary(workdir: Path) -> dict:
    """Collect the canary tree and assert the fail-closed selector drops every secret node."""
    data = run_private("canary", "canary", "en")
    selected, stats = select_nodes(data["nodes"], "canary")
    leaked = secret_hit(*[x for s in selected for x in (s["name"], s["desc"], s["text"])])
    # A public paragraph in the canary subtree must survive selection.
    public = any("Public paragraph" in (s["text"] or "") for s in selected)
    result = {"raw_nodes": len(data["nodes"]), "selected": len(selected),
              "dropped_secret": stats["dropped_secret"], "secret_leaked": leaked,
              "public_kept": public, "ok": bool(not leaked and public and stats["dropped_secret"] >= 2)}
    (workdir / "canary.json").write_text(json.dumps({"raw": data, "result": result}, indent=1),
                                         encoding="utf-8")
    return result


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(Path.home() / ".local/share/gorca-training/corpus-v1"))
    ap.add_argument("--work", default="")
    ap.add_argument("--build-only", action="store_true")
    ap.add_argument("--sources", default="chromium,firefox,gtk4,gtk3,harness")
    ap.add_argument("--skip-canary", action="store_true")
    ap.add_argument("--public-sample",
                    default=str(ROOT / "tools/research/weights/fixtures/"
                                "real_corpus_public_sample.json"))
    args = ap.parse_args()
    out_dir = Path(args.out).expanduser()
    work = Path(args.work).expanduser() if args.work else out_dir / "work"
    work.mkdir(parents=True, exist_ok=True)
    sources = [s.strip() for s in args.sources.split(",") if s.strip()]
    if args.build_only:
        raw = {p.stem: json.loads(p.read_text(encoding="utf-8"))
               for p in sorted((out_dir / "raw").glob("*.json"))}
        if not raw:
            # Fall back to the work dir raw copies produced by this run.
            raw = {p.stem: json.loads(p.read_text(encoding="utf-8"))
                   for p in sorted((out_dir / "raw").glob("*.json"))}
    else:
        raw = extract_all(work, sources)
        # Persist raw extractions in the output dir so --build-only can reuse them.
        (out_dir / "raw").mkdir(parents=True, exist_ok=True)
        for name, payload in raw.items():
            (out_dir / "raw" / f"{name}.json").write_text(
                json.dumps(payload, ensure_ascii=False), encoding="utf-8")
    canary = {"skipped": True}
    if not args.skip_canary and not args.build_only:
        canary = run_canary(work)
        print(f"canary: {canary}", file=sys.stderr)
        if not canary.get("ok"):
            raise RuntimeError(f"privacy canary failed: {canary}")
    corpus = build_corpus(work, out_dir, raw)
    # Small sanitized public-safe sample (synthetic scenario text only, no personal data) for
    # future repo tests; full corpus stays local in the ignored training directory.
    sample_path = Path(args.public_sample).expanduser()
    sample_nodes = [dict(n) for n in corpus["nodes"]
                    if n["source"] == "chromium-en" and n["topic"] == "t13"]
    # include all five languages of one held-out topic (chromium-<lang> sources)
    sample_nodes = [dict(n) for n in corpus["nodes"]
                    if n["topic"] == "t13" and n["source"].startswith("chromium-")
                    and n["split"] == "heldout"]
    sample_path.parent.mkdir(parents=True, exist_ok=True)
    sample_path.write_text(json.dumps({
        "schema": "gorca.training.corpus.public_sample.v1",
        "description": ("Sanitized sample of one held-out topic across en/ru/de/zh/ar from the "
                        "local synthetic real-app corpus (Chromium); no personal data."),
        "nodes": sample_nodes,
    }, ensure_ascii=False, indent=1), encoding="utf-8")
    from collections import Counter
    langs = Counter(n["lang"] for n in corpus["nodes"])
    splits = Counter(n["split"] for n in corpus["nodes"])
    sources_c = Counter(n["source"].split("-")[0] for n in corpus["nodes"])
    kinds = Counter(n["kind"] for n in corpus["nodes"])
    clusters = len({n["cluster"] for n in corpus["nodes"]})
    manifest = {
        "corpus_id": corpus["corpus_id"],
        "corpus_sha256": corpus["corpus_sha256"],
        "nodes": len(corpus["nodes"]),
        "clusters": clusters,
        "languages": dict(langs),
        "splits": dict(splits),
        "sources": dict(sources_c),
        "kinds": dict(kinds),
        "canary": canary,
        "mask_checks": corpus["privacy"]["mask_checks"],
        "privacy_report": str(out_dir / "privacy_report.json"),
        "corpus_path": str(out_dir / "corpus.json"),
    }
    (out_dir / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2),
                                          encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
