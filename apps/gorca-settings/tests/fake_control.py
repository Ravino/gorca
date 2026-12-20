#!/usr/bin/python3
"""Fake org.gorca.Control1 server for the gorca-settings tests (private session only).

Implements the ADR-0011 section 2.3 contract on the session bus with a fixture schema, an
in-memory config model (layers, deltas, profiles, dictionaries, symbols, commands, extensions,
cues, voices) and the fd-based import/export/viewer paths. Nothing is persisted beyond the
process lifetime and the file is never installed.

    /usr/bin/python3 apps/gorca-settings/tests/fake_control.py --lang en --log /tmp/fake.log

Prints `READY` on stdout once the name is owned and every object is registered. Callers start
it in its own process group and terminate that recorded PID (never by name or pattern).
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import re
import socket
import sys
import threading
import time
import traceback
from pathlib import Path
from typing import Any

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

NAME = "org.gorca.Control1"
PATH = "/org/gorca/Control1"
XML_PATH = Path(__file__).resolve().parent.parent / "org.gorca.Control1.xml"

FLAG_BASE, FLAG_APP, FLAG_DOC, FLAG_FOCUS = 1, 2, 4, 8
FLAG_VENDOR, FLAG_PRIVACY, FLAG_RESTART, FLAG_ADVANCED = 16, 32, 64, 128


class DBusError(Exception):
    def __init__(self, name: str, message: str) -> None:
        super().__init__(message)
        self.name = err(name)
        self.message = message


def err(name: str) -> str:
    return name if name.startswith("org.") else "org.gorca.Control1.Error." + name


# ---- fixture schema -------------------------------------------------------------------------
# Labels, helps, section titles and option labels are (en, ru).
SECTIONS = [
    ("general", ("General", "Общие")),
    ("speech", ("Speech", "Речь")),
    ("echo", ("Echo", "Эхо")),
    ("editing", ("Editing", "Редактирование")),
    ("verbosity", ("Verbosity", "Подробность")),
    ("report", ("Reports", "Оповещения")),
    ("keyboard", ("Keyboard", "Клавиатура")),
    ("profiles", ("Profiles", "Профили")),
    ("sounds", ("Sounds and cues", "Звуки и сигналы")),
    ("extensions", ("Extensions", "Расширения")),
    ("browse", ("Browse mode", "Режим просмотра")),
    ("terminal", ("Terminal", "Терминал")),
    ("plugins", ("Plugins", "Плагины")),
    ("ext.demo", ("Demo extension", "Демонстрационное расширение")),
]

OPT = {
    "interface_language": [("en", ("English", "Английский")), ("ru", ("Russian", "Русский"))],
    "backend": [("auto", ("Automatic", "Автоматически")), ("ssip", ("Speech Dispatcher (SSIP)", "Speech Dispatcher (SSIP)")), ("voicego", ("voicego", "voicego"))],
    "punctuation": [("none", ("None", "Нет")), ("some", ("Some", "Некоторые")), ("most", ("Most", "Большинство")), ("all", ("All", "Все"))],
    "word": [("auto", ("Automatic", "Автоматически")), ("char", ("By character", "Посимвольно")), ("word", ("By word", "Пословно"))],
    "verbosity": [("brief", ("Brief", "Кратко")), ("normal", ("Normal", "Обычно")), ("verbose", ("Verbose", "Подробно"))],
    "progress": [("off", ("Off", "Выключено")), ("speech", ("Speech", "Речью")), ("tone", ("Tone", "Тоном")), ("both", ("Speech and tone", "Речью и тоном"))],
    "preset": [("nvda", ("NVDA", "NVDA")), ("orca", ("Orca", "Orca"))],
    "error_feedback": [("speech", ("Speech", "Речью")), ("cue", ("Cue", "Сигналом")), ("both", ("Speech and cue", "Речью и сигналом")), ("off", ("Off", "Выключено"))],
    "blank_mode": [("first", ("First", "Первый")), ("second", ("Second", "Второй"))],
}

# path, type, default, bounds, section, flags, since, label(en, ru), help(en, ru)
KEYS = [
    ("ui.language", "enum", "en", {"options": "interface_language"}, "general", FLAG_BASE, 4,
     ("Interface language", "Язык интерфейса"),
     ("Language of the settings application and spoken messages.", "Язык приложения настроек и речевых сообщений.")),
    ("speech.rate", "int", 50, {"min": 0, "max": 100, "step": 1}, "speech", FLAG_APP, 1,
     ("Speech rate", "Скорость речи"),
     ("Speaking rate from 0 (slowest) to 100 (fastest).", "Скорость речи от 0 (медленнее) до 100 (быстрее).")),
    ("speech.pitch", "int", 50, {"min": 0, "max": 100, "step": 1}, "speech", FLAG_APP, 1,
     ("Speech pitch", "Тон речи"),
     ("Voice pitch from 0 (lowest) to 100 (highest).", "Высота голоса от 0 (ниже) до 100 (выше).")),
    ("speech.volume", "int", 100, {"min": 0, "max": 100, "step": 1}, "speech", FLAG_APP | FLAG_PRIVACY, 1,
     ("Speech volume", "Громкость речи"),
     ("Speech volume from 0 (silent) to 100 (loudest).", "Громкость речи от 0 (тихо) до 100 (громче).")),
    ("speech.backend", "enum", "auto", {"options": "backend"}, "speech", FLAG_BASE | FLAG_RESTART, 1,
     ("Speech backend", "Речевой сервер"),
     ("Speech server used for reading; takes effect after restart.", "Речевой сервер для чтения; изменения вступают в силу после перезапуска.")),
    ("speech.voice", "str", "", {"max_len": 64}, "speech", FLAG_APP, 1,
     ("Preferred voice", "Основной голос"),
     ("Voice name passed to the speech server; empty selects the default.", "Имя голоса для речевого сервера; пустое значение выбирает голос по умолчанию.")),
    ("speech.language", "str", "", {"max_len": 35}, "speech", FLAG_APP, 1,
     ("Speech language", "Язык речи"),
     ("BCP-47 language tag such as en or ru; empty detects the voice language.", "Тег языка BCP-47, например en или ru; пустое значение определяет язык голоса.")),
    ("speech.punctuation", "enum", "some", {"options": "punctuation"}, "speech", FLAG_APP, 1,
     ("Punctuation level", "Уровень пунктуации"),
     ("How much punctuation is spoken.", "Сколько знаков препинания произносится.")),
    ("speech.caps", "strlist", ["pitch"], {"max_len": 32}, "speech", FLAG_APP, 1,
     ("Capital letter signals", "Сигналы заглавных букв"),
     ("Signals used for capital letters: pitch, say.", "Сигналы для заглавных букв: pitch, say.")),
    ("speech.dictionaries", "bool", True, {}, "speech", FLAG_APP, 3,
     ("Use pronunciation dictionaries", "Использовать словари произношения"),
     ("Apply the pronunciation dictionaries when speaking.", "Применять словари произношения при речи.")),
    ("speech.voices", "strlist", [], {"max_len": 128}, "speech", FLAG_APP, 1,
     ("Configured voices", "Настроенные голоса"),
     ("Voices listed in the voice chooser.", "Голоса, доступные в выборе голоса.")),
    ("echo.typed_characters", "bool", True, {}, "echo", FLAG_APP, 1,
     ("Speak typed characters", "Озвучивать вводимые символы"),
     ("Read every character typed into an editable field.", "Произносить каждый символ, введённый в поле редактирования.")),
    ("echo.typed_words", "bool", False, {}, "echo", FLAG_APP, 1,
     ("Speak typed words", "Озвучивать вводимые слова"),
     ("Read completed words when typing.", "Произносить слова после ввода.")),
    ("echo.command_keys", "bool", False, {}, "echo", FLAG_APP, 1,
     ("Speak command keys", "Озвучивать командные клавиши"),
     ("Read shortcut keys that invoke commands.", "Произносить клавиши сочетаний, вызывающих команды.")),
    ("editing.word", "enum", "auto", {"options": "word"}, "editing", FLAG_APP, 1,
     ("Word movement", "Перемещение по словам"),
     ("How the word movement commands split text.", "Как команды перемещения делят текст на слова.")),
    ("editing.boundary", "strlist", ["cue"], {"max_len": 32}, "editing", FLAG_APP, 1,
     ("Line boundary feedback", "Сигнал границы строки"),
     ("Feedback at the start or end of a line: cue, say.", "Обратная связь в начале или конце строки: cue, say.")),
    ("verbosity.level", "enum", "normal", {"options": "verbosity"}, "verbosity", FLAG_BASE, 1,
     ("Verbosity level", "Уровень подробности"),
     ("How much detail is spoken for each object.", "Сколько подробностей сообщается об объекте.")),
    ("report.progress", "enum", "off", {"options": "progress"}, "report", FLAG_BASE, 3,
     ("Progress reporting", "Сообщения о выполнении"),
     ("How loading and busy states are reported.", "Как сообщается о загрузке и занятости.")),
    ("report.diagnostics", "bool", True, {}, "report", FLAG_BASE, 2,
     ("Diagnostics announcements", "Оповещения диагностики"),
     ("Announce problems found in the configuration.", "Сообщать о проблемах в конфигурации.")),
    ("keyboard.preset", "enum", "nvda", {"options": "preset"}, "keyboard", FLAG_BASE, 1,
     ("Keyboard preset", "Набор клавиш"),
     ("Preset used for command bindings.", "Набор сочетаний клавиш для команд.")),
    ("keyboard.modifiers", "strlist", ["Insert", "KP_Insert"], {"max_len": 128}, "keyboard", FLAG_BASE, 1,
     ("Screen reader modifier keys", "Клавиши-модификаторы"),
     ("Keys that act as the screen reader modifier.", "Клавиши, работающие как модификатор экранного диктора.")),
    ("keyboard.multi_press_ms", "int", 500, {"min": 100, "max": 2000, "step": 50}, "keyboard", FLAG_BASE | FLAG_ADVANCED, 1,
     ("Multi-press timeout", "Таймаут многократного нажатия"),
     ("Time to press a key again for multi-press commands.", "Время повторного нажатия для команд многократного нажатия.")),
    ("profiles.rows", "map", {}, {}, "profiles", FLAG_BASE, 2,
     ("Profile enable overrides", "Переопределения включения профилей"),
     ("Per-profile enable overrides for read-only profile rows.", "Переопределения включения профилей только для чтения.")),
    ("terminal.settle_ms", "int", 30, {"min": 10, "max": 200, "step": 10}, "terminal", FLAG_APP, 1,
     ("Terminal settle time", "Задержка терминала"),
     ("Delay before terminal content is read after output stops.", "Задержка перед чтением содержимого терминала после остановки вывода.")),
    ("terminal.secret_regex", "str", "", {"max_len": 256}, "terminal", FLAG_APP | FLAG_PRIVACY, 1,
     ("Terminal secret prompt pattern", "Шаблон секретного приглашения терминала"),
     ("Regular expression marking password prompts in the terminal.", "Регулярное выражение для парольных приглашений терминала.")),
    ("browse.enabled", "bool", True, {}, "browse", FLAG_APP, 1,
     ("Browse mode enabled", "Режим просмотра"),
     ("Enable browse mode for web documents.", "Включить режим просмотра для веб-документов.")),
    ("sounds.enabled", "bool", True, {}, "sounds", FLAG_BASE, 3,
     ("Sound cues enabled", "Звуковые сигналы"),
     ("Play audio cues for events.", "Воспроизводить звуковые сигналы событий.")),
    ("sounds.error", "enum", "speech", {"options": "error_feedback"}, "sounds", FLAG_BASE, 3,
     ("Error feedback", "Обратная связь при ошибках"),
     ("How errors are signalled.", "Как сообщается об ошибках.")),
    ("sounds.tones", "map", {"bell": True, "chime": False}, {}, "sounds", FLAG_BASE, 3,
     ("Tone cues", "Тоновые сигналы"),
     ("Named tones the speech server may play.", "Именованные тоны, которые может воспроизвести речевой сервер.")),
    ("extensions.disabled", "strlist", [], {"max_len": 128}, "extensions", FLAG_BASE | FLAG_RESTART, 4,
     ("Disabled extensions", "Отключённые расширения"),
     ("Extension ids that are not loaded; takes effect after restart.", "Идентификаторы расширений, которые не загружаются; после перезапуска.")),
    ("plugins.enabled", "bool", False, {}, "plugins", FLAG_BASE | FLAG_RESTART, 1,
     ("Plugin runtime", "Среда плагинов"),
     ("Load WASM plugins at startup; takes effect after restart.", "Загружать WASM-плагины при запуске; после перезапуска.")),
    ("ext.demo.custom", "bool", False, {}, "ext.demo", FLAG_VENDOR, 1,
     ("Demo extension feature", "Функция демонстрационного расширения"),
     ("Example boolean provided by an extension manifest.", "Пример логического параметра из манифеста расширения.")),
    ("ext.demo.tags", "strlist", [], {"max_len": 64}, "ext.demo", FLAG_VENDOR, 1,
     ("Demo extension tags", "Метки демонстрационного расширения"),
     ("Example list provided by an extension manifest.", "Пример списка из манифеста расширения.")),
    # Extension keys with optional empty help (ADR-0011): the GUI must still describe them.
    ("ext.demo.blank_flag", "bool", False, {}, "ext.demo", FLAG_VENDOR, 1,
     ("Demo silent switch", "Демонстрационный переключатель"), ("", "")),
    ("ext.demo.blank_mode", "enum", "first", {"options": "blank_mode"}, "ext.demo", FLAG_VENDOR, 1,
     ("Demo silent choice", "Демонстрационный выбор"), ("", "")),
    ("ext.demo.blank_limit", "int", 1, {"min": 0, "max": 5, "step": 1}, "ext.demo", FLAG_VENDOR, 1,
     ("Demo silent count", "Демонстрационный счётчик"), ("", "")),
    ("ext.demo.blank_text", "str", "", {"max_len": 32}, "ext.demo", FLAG_VENDOR, 1,
     ("Demo silent text", "Демонстрационный текст"), ("", "")),
    ("general.extra_map", "map", {"alpha": True}, {}, "general", FLAG_BASE, 1,
     ("Extra flags", "Дополнительные флаги"),
     ("Example map of named boolean flags.", "Пример таблицы именованных логических флагов.")),
]

KEY_BY_PATH = {k[0]: k for k in KEYS}
VALUE_SIGS = {"bool": "b", "int": "x", "enum": "s", "str": "s", "strlist": "as", "map": "a{sb}"}


def lang_idx(lang: str) -> int:
    return 1 if (lang or "").lower().startswith("ru") else 0


def encode_value(ty: str, value: Any) -> GLib.Variant:
    if ty == "bool":
        return GLib.Variant("b", bool(value))
    if ty == "int":
        return GLib.Variant("x", int(value))
    if ty in ("enum", "str"):
        return GLib.Variant("s", str(value))
    if ty == "strlist":
        return GLib.Variant("as", [str(x) for x in value])
    if ty == "map":
        return GLib.Variant("a{sb}", {str(k): bool(v) for k, v in value.items()})
    raise DBusError("Failed", "unknown type " + ty)


def decode_value(ty: str, variant: GLib.Variant) -> Any:
    if variant.get_type_string() == "v":
        variant = variant.get_variant()
    sig = variant.get_type_string()
    want = VALUE_SIGS.get(ty)
    if want is None:
        raise DBusError("Failed", "unknown type " + ty)
    if ty == "int":
        if sig not in ("x", "t", "i", "u", "n", "q"):
            raise DBusError("Invalid", "wrong value type %s for int" % sig)
        return int(variant.unpack())
    if sig != want:
        raise DBusError("Invalid", "wrong value type %s for %s" % (sig, ty))
    if ty == "bool":
        return variant.get_boolean()
    if ty in ("enum", "str"):
        return variant.get_string()
    return variant.unpack()


def diags_variant(diags: list[tuple[str, str, str, str]]) -> GLib.Variant:
    return GLib.Variant("a(ssss)", [tuple(d) for d in diags])


def diags_reply(diags: list[tuple[str, str, str, str]]) -> GLib.Variant:
    return GLib.Variant.new_tuple(diags_variant(diags))


def dict_entries(variant: GLib.Variant):
    for i in range(variant.n_children()):
        e = variant.get_child_value(i)
        yield e.get_child_value(0).get_string(), e.get_child_value(1)


def inner(v: GLib.Variant) -> GLib.Variant:
    return v.get_variant() if v.get_type_string() == "v" else v


def parse_triggers_in(v: GLib.Variant) -> list[dict[str, Any]]:
    out = []
    for i in range(v.n_children()):
        tv = v.get_child_value(i)
        if tv.get_type_string() == "(a{sv})":
            tv = tv.get_child_value(0)
        trig: dict[str, Any] = {}
        for key, val in dict_entries(tv):
            iv = inner(val)
            sig = iv.get_type_string()
            if key == "app":
                app = {}
                for akey, aval in dict_entries(iv):
                    aiv = inner(aval)
                    app[akey] = list(aiv.unpack()) if aiv.get_type_string() == "as" else [str(aiv.unpack())]
                trig["app"] = app
            elif key == "kind":
                trig["kind"] = iv.get_string()
            else:
                trig[key] = iv.unpack()
        out.append(trig)
    return out


# ---- in-memory state ------------------------------------------------------------------------
class FakeState:
    def __init__(self, lang: str, save_error: str = "", reload_warning: bool = False,
                 save_delay_ms: int = 0, profile_warning: bool = False,
                 voices_count: int = 0, voices_delay_once_ms: int = 0,
                 slow_pages_ms: int = 0, slow_core_ms: int = 0,
                 export_stall_ms: int = 0) -> None:
        self.save_error = save_error
        self.reload_warning = reload_warning
        self.save_delay_ms = int(save_delay_ms)
        self.profile_warning = bool(profile_warning)
        self.voices_delay_once_ms = int(voices_delay_once_ms)
        self._voices_calls = 0
        self.slow_pages_ms = int(slow_pages_ms)
        self.slow_core_ms = int(slow_core_ms)
        self.export_stall_ms = int(export_stall_ms)
        self.ui_language = "ru" if lang.lower().startswith("ru") else "en"
        self.safe_mode = False
        self.safe_mode_marker: bool | None = None
        self.log_path: str | None = None
        self.hooks: dict[str, Any] = {}
        base = self.ui_language
        self.file_values: dict[str, dict[str, Any]] = {
            "global": {
                "ui.language": base,
                "speech.rate": 50,
                "speech.pitch": 50,
                "speech.volume": 100,
                "speech.backend": "auto",
                "speech.voice": "",
                "speech.language": "",
                "speech.punctuation": "some",
                "speech.caps": ["pitch"],
                "speech.dictionaries": True,
                "speech.voices": [],
                "echo.typed_characters": True,
                "echo.typed_words": False,
                "echo.command_keys": False,
                "editing.word": "auto",
                "editing.boundary": ["cue"],
                "verbosity.level": "normal",
                "report.progress": "off",
                "report.diagnostics": True,
                "keyboard.preset": "nvda",
                "keyboard.modifiers": ["Insert", "KP_Insert", "Caps_Lock"],
                "keyboard.multi_press_ms": 500,
                "terminal.settle_ms": 30,
                "terminal.secret_regex": "",
                "browse.enabled": True,
                "sounds.enabled": True,
                "sounds.error": "speech",
                "sounds.tones": {"bell": True, "chime": False},
                "extensions.disabled": [],
                "plugins.enabled": False,
                "ext.demo.custom": False,
                "ext.demo.tags": [],
                "general.extra_map": {"alpha": True},
            },
            "profile:firefox-1a2b3c4d": {"speech.rate": 60, "speech.pitch": 55},
            "profile:terminal-9f8e7d6c": {"speech.rate": 45, "terminal.settle_ms": 20},
            "profile:gorca/vscode": {"browse.enabled": True, "ext.demo.custom": True},
            "profile:ext/demo": {"ext.demo.tags": ["demo"]},
        }
        self.initial_profiles: list[dict[str, Any]] = [
            {
                "id": "firefox-1a2b3c4d", "name": "Firefox", "kind": "user",
                "enabled": True, "dirty": False, "created": False, "pending_delete": False,
                "triggers": [{"kind": "app", "app": {"name": ["firefox", "Firefox"], "exe": ["firefox"], "desktop_id": ["firefox"]}}],
            },
            {
                "id": "terminal-9f8e7d6c", "name": "Terminal", "kind": "user",
                "enabled": True, "dirty": False, "created": False, "pending_delete": False,
                "triggers": [{"kind": "app", "app": {"name": ["gnome-terminal-server", "Terminal"], "exe": ["gnome-terminal-server"], "desktop_id": ["org.gnome.Terminal"]}}],
            },
            {
                "id": "gorca/vscode", "name": "Visual Studio Code", "kind": "first-party",
                "enabled": True, "dirty": False, "created": False, "pending_delete": False,
                "triggers": [{"kind": "app", "app": {"name": ["Visual Studio Code", "vscode"], "exe": ["code"], "desktop_id": ["code"]}}],
            },
            {
                "id": "ext/demo", "name": "Demo Extension", "kind": "third-party",
                "enabled": True, "dirty": False, "created": False, "pending_delete": False,
                "triggers": [{"kind": "window", "app": {"exe": ["demo"]}, "title": "Demo*", "window_kind": "normal"}],
            },
        ]
        self.base_profiles = copy.deepcopy(self.initial_profiles)
        self.profiles = copy.deepcopy(self.initial_profiles)
        self.deltas: dict[str, dict[str, Any]] = {}
        self.removals: dict[str, set[str]] = {}
        self.modified_profiles: set[str] = set()
        self._counter = 0
        self.pins: dict[str, str] = {"firefox": "firefox-1a2b3c4d"}
        self.dicts: dict[str, dict[str, Any]] = {
            "default": {"id": "default", "kind": "user", "path": "~/.config/gorca/dictionaries/default.toml",
                        "writable": True, "active": True, "diags": []},
            "voice:en": {"id": "voice:en", "kind": "voice", "path": "~/.config/gorca/dictionaries/voice-en.toml",
                         "writable": True, "active": False, "diags": []},
            "profile:firefox-1a2b3c4d": {"id": "profile:firefox-1a2b3c4d", "kind": "profile",
                                         "path": "~/.config/gorca/profiles/firefox-1a2b3c4d.toml",
                                         "writable": True, "active": False, "diags": []},
            "temporary": {"id": "temporary", "kind": "temporary", "path": "session",
                          "writable": True, "active": False, "diags": []},
            "ext:demo:rules": {"id": "ext:demo:rules", "kind": "extension", "path": "/usr/share/gorca/demo/rules.toml",
                               "writable": False, "active": False, "diags": []},
        }
        self.rules: dict[str, list[dict[str, Any]]] = {
            "default": [
                {"id": 1, "match": "word", "pattern": "gorca", "replace": "горка", "case": False, "lang": "ru"},
                {"id": 2, "match": "regex", "pattern": "NVDA", "replace": "NVDA screen reader", "case": True, "lang": "en"},
            ],
            "voice:en": [{"id": 3, "match": "word", "pattern": "Linux", "replace": "линукс", "case": False, "lang": "ru"}],
            "profile:firefox-1a2b3c4d": [],
            "temporary": [],
            "ext:demo:rules": [{"id": 4, "match": "word", "pattern": "demo", "replace": "demo rule", "case": False, "lang": "en"}],
        }
        self._rule_id = 10
        self.symbols: dict[str, dict[str, Any]] = {
            "en": {"tag": "en", "path": "~/.config/gorca/symbols-en.dic", "writable": True, "shipped": False},
            "ru": {"tag": "ru", "path": "~/.config/gorca/symbols-ru.dic", "writable": True, "shipped": False},
            "math": {"tag": "math", "path": "/usr/share/gorca/symbols/math.dic", "writable": False, "shipped": True},
        }
        self.sym_rules: dict[str, list[dict[str, Any]]] = {
            "en": [
                {"id": 1, "key": ".", "name": "dot", "level": "all", "preserve": "none"},
                {"id": 2, "key": ",", "name": "comma", "level": "some", "preserve": "none"},
            ],
            "ru": [{"id": 1, "key": ".", "name": "точка", "level": "all", "preserve": "none"}],
            "math": [{"id": 1, "key": "=", "name": "equals", "level": "all", "preserve": "none"}],
        }
        self._sym_id = 10
        self.voices = [
            {"name": "en", "language": "en", "variant": "default", "source": "current"},
            {"name": "ru", "language": "ru", "variant": "default", "source": "configured"},
            {"name": "en-us", "language": "en", "variant": "variant", "source": "backend"},
            {"name": "ru-RU", "language": "ru", "variant": "variant", "source": "backend"},
        ]
        if voices_count > len(self.voices):
            for idx in range(len(self.voices), voices_count):
                self.voices.append({
                    "name": "voice-%04d" % idx, "language": "en",
                    "variant": "variant", "source": "backend",
                })
        self.cues = [
            ("lock-on", "lock-on", ("Lock on", "Блокировка включена"), True),
            ("error", "error", ("Error", "Ошибка"), True),
            ("mode", "mode", ("Mode change", "Смена режима"), True),
        ]
        self.commands = [
            {"name": "settings.open", "chord": "gorca+ctrl+comma", "overridden": False, "available": True,
             "help": ("Open the gorca settings window", "Открыть окно настроек gorca")},
            {"name": "speech.stop", "chord": "gorca", "overridden": False, "available": True,
             "help": ("Stop speech", "Остановить речь")},
            {"name": "text.say-all", "chord": "gorca+shift+s", "overridden": False, "available": True,
             "help": ("Read from here to the end", "Прочитать отсюда до конца")},
            {"name": "info.where-am-i", "chord": "gorca+tab", "overridden": False, "available": True,
             "help": ("Report the focused object and its surroundings", "Сообщить о текущем объекте и окружении")},
            {"name": "settings.save", "chord": "gorca+shift+s", "overridden": False, "available": True,
             "help": ("Save the current settings", "Сохранить текущие настройки")},
            {"name": "debug.node-info", "chord": "gorca+shift+d", "overridden": False, "available": False,
             "help": ("Report debug information about the focused object", "Сообщить отладочную информацию об объекте")},
        ]
        self.extensions = [
            {"id": "ext-gnome-shell", "name": "GNOME Shell support", "version": "0.1.0", "kind": "extension",
             "enabled": True, "running": True, "diags": []},
            {"id": "ext-vte", "name": "Terminal (VTE) support", "version": "0.1.0", "kind": "extension",
             "enabled": True, "running": False,
             "diags": [("not-loaded", "warning", "ext-vte", "The extension did not start.")]},
            {"id": "demo", "name": "Demo plugin", "version": "1.2.0", "kind": "plugin",
             "enabled": True, "running": True, "diags": []},
        ]
        self.viewer_count = 0
        self.viewer_sockets: list[socket.socket] = []

    def page_delay(self) -> None:
        if self.slow_pages_ms > 0:
            time.sleep(self.slow_pages_ms / 1000.0)

    def core_delay(self) -> None:
        if self.slow_core_ms > 0:
            time.sleep(self.slow_core_ms / 1000.0)

    # ---- localisation / logging / signals ----------------------------------------------------
    def loc(self, lang: str, pair: tuple[str, str]) -> str:
        return pair[lang_idx(lang)]

    def log(self, method: str, **fields: Any) -> None:
        if not self.log_path:
            return
        rec = {"t": round(time.time(), 3), "method": method}
        rec.update(fields)
        with open(self.log_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")

    def changed(self, kinds: list[str]) -> None:
        cb = self.hooks.get("changed")
        if cb:
            cb(kinds)

    def props(self, props: dict[str, Any]) -> None:
        cb = self.hooks.get("props")
        if cb:
            cb(props)

    def diag(self, code: str, severity: str, path: str, message: str) -> tuple[str, str, str, str]:
        return (code, severity, path, message)

    # ---- schema ------------------------------------------------------------------------------
    def _key_variant(self, row: tuple, lang: str) -> GLib.Variant:
        path, ty, default, bounds, section, flags, since, label, help_ = row
        li = lang_idx(lang)
        bv: dict[str, GLib.Variant] = {}
        for key, val in bounds.items():
            if key in ("min", "max", "step"):
                bv[key] = GLib.Variant("x", int(val))
            elif key == "max_len":
                bv[key] = GLib.Variant("u", int(val))
            elif key == "options":
                bv[key] = GLib.Variant("a(ss)", [(v, pair[li]) for v, pair in OPT[val]])
        return GLib.Variant(
            "(ssva{sv}sssuu)",
            (path, ty, encode_value(ty, default), bv, label[li], help_[li], section, flags, since),
        )

    def get_schema(self, lang: str) -> GLib.Variant:
        self.core_delay()
        li = lang_idx(lang)
        keys = GLib.Variant.new_array(
            GLib.VariantType.new("(ssva{sv}sssuu)"),
            [self._key_variant(row, lang) for row in KEYS],
        )
        sections = GLib.Variant.new_array(
            GLib.VariantType.new("(ss)"),
            [GLib.Variant.new_tuple(GLib.Variant("s", sid), GLib.Variant("s", pair[li])) for sid, pair in SECTIONS],
        )
        return GLib.Variant.new_tuple(keys, sections)

    def _defaults(self) -> dict[str, Any]:
        return {row[0]: copy.deepcopy(row[2]) for row in KEYS}

    def _row_values(self, target: str) -> dict[str, Any]:
        if target == "global":
            base = dict(self.file_values.get("global", {}))
            for k in self.removals.get(target, set()):
                base.pop(k, None)
            base.update(self.deltas.get(target, {}))
            return base
        if target.startswith("profile:"):
            pid = target[len("profile:"):]
            if not any(p["id"] == pid for p in self.profiles):
                if target not in self.file_values:
                    raise DBusError("Invalid", "unknown target " + target)
            base = dict(self.file_values.get(target, {}))
            for k in self.removals.get(target, set()):
                base.pop(k, None)
            base.update(self.deltas.get(target, {}))
            return base
        if target == "defaults" or target == "preset":
            return self._defaults()
        if target.startswith("row:"):
            rid = target[len("row:"):]
            return dict(self.file_values.get("profile:" + rid, {}))
        if target.startswith("ext-defaults:"):
            eid = target[len("ext-defaults:"):]
            prefix = "ext." + eid + "."
            return {k: copy.deepcopy(v) for k, v in self._defaults().items() if k.startswith(prefix)}
        raise DBusError("Invalid", "unknown target " + target)

    def get_layer(self, target: str) -> GLib.Variant:
        values = self._row_values(target)
        out: dict[str, GLib.Variant] = {}
        for path, val in values.items():
            row = KEY_BY_PATH.get(path)
            if row is None:
                continue
            out[path] = encode_value(row[1], val)
        return GLib.Variant.new_tuple(GLib.Variant("a{sv}", out))

    def _is_dirty(self) -> bool:
        if any(self.deltas.values()) or any(self.removals.values()):
            return True
        if self.modified_profiles:
            return True
        return any(p["created"] or p["pending_delete"] for p in self.profiles)

    def dirty_map(self) -> GLib.Variant:
        self.core_delay()
        targets = set(self.deltas) | set(self.removals)
        out: dict[str, list[str]] = {}
        for t in targets:
            keys = set(self.deltas.get(t, {})) | set(self.removals.get(t, set()))
            if keys:
                out[t] = sorted(keys)
        return GLib.Variant.new_tuple(GLib.Variant("a{sas}", out))

    def _layer_value(self, target: str, key: str) -> Any:
        row = KEY_BY_PATH.get(key)
        fallback = copy.deepcopy(row[2]) if row else None
        if target in ("defaults", "preset"):
            return fallback
        vals = self._row_values(target)
        if key in vals:
            return vals[key]
        return fallback

    def _profile_matches(self, profile: dict[str, Any], ctx: dict[str, str]) -> bool:
        if profile.get("pending_delete") or not profile.get("enabled", True):
            return False
        trigs = profile.get("triggers") or []
        if not trigs:
            return False
        for trig in trigs:
            kind = trig.get("kind", "app")
            app = trig.get("app") or {}
            if kind in ("app", "window", "site"):
                if not app and kind != "window":
                    continue
                matched = False
                any_field = False
                for field_src, field_dst in (("name", "app"), ("exe", "exe"), ("desktop_id", "desktop_id")):
                    wanted = app.get(field_src) or []
                    if wanted:
                        any_field = True
                        got = ctx.get(field_dst)
                        if got and any(got.lower() == str(w).lower() for w in wanted):
                            matched = True
                if kind == "window":
                    title = trig.get("title")
                    if title:
                        any_field = True
                        got = ctx.get("window", "")
                        pat = title.replace("*", "")
                        if got and pat.lower() in got.lower():
                            matched = True
                if kind == "site":
                    host = trig.get("host")
                    if host:
                        any_field = True
                        if ctx.get("host", "").lower() == str(host).lower():
                            matched = True
                if any_field and matched:
                    return True
            elif kind == "context":
                want = trig.get("context")
                if want and ctx.get("context", "").lower() == str(want).lower():
                    return True
        return False

    def get_effective(self, ctx: dict[str, str], keys: list[str]) -> GLib.Variant:
        self.core_delay()
        allowed = {"app", "exe", "desktop_id", "window", "window_kind", "context", "host", "path"}
        for k in ctx:
            if k not in allowed:
                raise DBusError("Invalid", "unknown ctx key " + k)
        paths = keys if keys else [row[0] for row in KEYS]
        out: dict[str, tuple[str, str, GLib.Variant, bool]] = {}
        default = self._defaults()
        rows = [p for p in self.profiles if p["kind"] != "user"]
        users = [p for p in self.profiles if p["kind"] == "user"]
        ordered = rows + users
        for path in paths:
            row = KEY_BY_PATH.get(path)
            if row is None:
                continue
            ty = row[1]
            layer = "default"
            source = ""
            value = copy.deepcopy(default[path])
            dirty = False
            # global file + delta
            gvals = self._row_values("global")
            if path in gvals:
                value = copy.deepcopy(gvals[path])
                layer = "user-base"
                source = ""
                dirty = path in self.deltas.get("global", {})
            for p in ordered:
                if not self._profile_matches(p, ctx):
                    continue
                ptarget = "profile:" + p["id"]
                pvals = self._row_values(ptarget)
                if path not in pvals:
                    continue
                if p["kind"] != "user" and not row[5] & (FLAG_APP | FLAG_DOC | FLAG_FOCUS):
                    continue
                value = copy.deepcopy(pvals[path])
                dirty = path in self.deltas.get(ptarget, {})
                if p["kind"] == "first-party":
                    layer, source = "first-party", "gorca/" + p["id"].split("/")[-1]
                elif p["kind"] == "third-party":
                    layer, source = "third-party", p["id"]
                else:
                    layer, source = "profile", p["id"]
            out[path] = (layer, source, encode_value(ty, value), dirty)
        return GLib.Variant.new_tuple(GLib.Variant("a{s(ssvb)}", out))

    # ---- settings writes ---------------------------------------------------------------------
    def _target_exists(self, target: str) -> bool:
        if target == "global":
            return True
        if target.startswith("profile:"):
            pid = target[len("profile:"):]
            return any(p["id"] == pid for p in self.profiles)
        return False

    def _validate_value(self, path: str, raw: GLib.Variant, lang: str, target: str):
        row = KEY_BY_PATH.get(path)
        if row is None:
            return None, self.diag("unknown-key", "error", path, self.loc(lang, ("Unknown setting key.", "Неизвестный ключ настройки.")))
        ty = row[1]
        try:
            iv = inner(raw)
            val = decode_value(ty, iv)
        except DBusError:
            return None, self.diag("wrong-type", "error", path, self.loc(lang, ("The value has the wrong type.", "Неверный тип значения.")))
        bounds = row[3]
        if ty == "int":
            mn, mx = bounds.get("min"), bounds.get("max")
            if (mn is not None and val < mn) or (mx is not None and val > mx):
                msg = self.loc(lang, ("Value must be between %d and %d." % (mn, mx), "Значение должно быть от %d до %d." % (mn, mx)))
                return None, self.diag("range", "error", path, msg)
        if ty == "enum":
            values = [v for v, _ in OPT[bounds["options"]]]
            if val not in values:
                return None, self.diag("wrong-type", "error", path, self.loc(lang, ("Unknown option value.", "Неизвестное значение варианта.")))
        if ty == "str" and bounds.get("max_len") is not None and len(val) > bounds["max_len"]:
            return None, self.diag("range", "error", path, self.loc(lang, ("Text is too long.", "Слишком длинный текст.")))
        if target.startswith("profile:"):
            pid = target[len("profile:"):]
            prof = next((p for p in self.profiles if p["id"] == pid), None)
            if prof is not None and prof["kind"] != "user":
                return None, self.diag("forbidden-layer", "error", path,
                                       self.loc(lang, ("This profile row is read-only.", "Эта строка профиля доступна только для чтения.")))
            if row[5] & FLAG_BASE:
                return None, self.diag("forbidden-layer", "error", path,
                                       self.loc(lang, ("This setting can only be changed globally.", "Эту настройку можно изменить только глобально.")))
        return (ty, val), None

    def set_value(self, target: str, key: str, raw: GLib.Variant) -> GLib.Variant:
        if not self._target_exists(target):
            raise DBusError("Invalid", "unknown target " + target)
        lang = self.ui_language
        parsed, d = self._validate_value(key, raw, lang, target)
        if d is not None:
            self.log("Settings.Set", target=target, key=key, error=d[0])
            return diags_reply([d])
        ty, val = parsed
        self.log("Settings.Set", target=target, key=key, value=val)
        self.deltas.setdefault(target, {})[key] = val
        self.removals.setdefault(target, set()).discard(key)
        was_dirty = self._is_dirty()
        self.changed(["settings"])
        if not was_dirty:
            self.props({"Dirty": True})
        return diags_reply([])

    def reset(self, target: str, key: str) -> GLib.Variant:
        if not self._target_exists(target):
            raise DBusError("Invalid", "unknown target " + target)
        lang = self.ui_language
        row = KEY_BY_PATH.get(key)
        if row is None:
            return diags_reply([self.diag("unknown-key", "error", key,
                                            self.loc(lang, ("Unknown setting key.", "Неизвестный ключ настройки.")))])
        if target.startswith("profile:"):
            pid = target[len("profile:"):]
            prof = next((p for p in self.profiles if p["id"] == pid), None)
            if prof is not None and prof["kind"] != "user":
                return diags_reply([self.diag("forbidden-layer", "error", key,
                                                self.loc(lang, ("This profile row is read-only.", "Эта строка профиля доступна только для чтения.")))])
            if row[5] & FLAG_BASE:
                return diags_reply([self.diag("forbidden-layer", "error", key,
                                                self.loc(lang, ("This setting can only be changed globally.", "Эту настройку можно изменить только глобально.")))])
        self.log("Settings.Reset", target=target, key=key)
        if key in self.deltas.get(target, {}):
            del self.deltas[target][key]
            if not self.deltas[target]:
                del self.deltas[target]
        if key in self.file_values.get(target, {}):
            self.removals.setdefault(target, set()).add(key)
        self.changed(["settings"])
        self.props({"Dirty": self._is_dirty()})
        return diags_reply([])

    # ---- profiles ----------------------------------------------------------------------------
    def _trig_variant(self, trig: dict[str, Any]) -> GLib.Variant:
        fields: dict[str, GLib.Variant] = {"kind": GLib.Variant("s", str(trig.get("kind", "app")))}
        app = trig.get("app")
        if isinstance(app, dict):
            af = {}
            for name in ("name", "exe", "desktop_id"):
                vals = app.get(name) or []
                if vals:
                    af[name] = GLib.Variant("as", [str(v) for v in vals])
            if af:
                fields["app"] = GLib.Variant("a{sv}", af)
        for key in ("title", "window_kind", "context", "host", "path"):
            if trig.get(key):
                fields[key] = GLib.Variant("s", str(trig[key]))
        return GLib.Variant("a{sv}", fields)

    def _profile_dirty(self, p: dict[str, Any]) -> bool:
        pid = p["id"]
        return bool(
            p.get("dirty") or p.get("created") or p.get("pending_delete") or pid in self.modified_profiles
            or self.deltas.get("profile:" + pid) or self.removals.get("profile:" + pid)
        )

    def profiles_list(self) -> GLib.Variant:
        self.core_delay()
        rows = []
        for p in self.profiles:
            trigs = GLib.Variant.new_array(
                GLib.VariantType.new("(a{sv})"),
                [GLib.Variant.new_tuple(self._trig_variant(t)) for t in p.get("triggers", [])],
            )
            row = GLib.Variant.new_tuple(
                GLib.Variant("s", p["id"]), GLib.Variant("s", p["name"]), GLib.Variant("s", p["kind"]),
                GLib.Variant("b", bool(p["enabled"])), GLib.Variant("b", self._profile_dirty(p)),
                GLib.Variant("b", bool(p.get("created"))), GLib.Variant("b", bool(p.get("pending_delete"))),
                trigs,
            )
            rows.append(row)
        arr = GLib.Variant.new_array(GLib.VariantType.new("(sssbbbba(a{sv}))"), rows)
        return GLib.Variant.new_tuple(arr)

    def profiles_create(self, name: str, triggers_raw: GLib.Variant) -> GLib.Variant:
        lang = self.ui_language
        def reply(pid: str, diags: list[tuple[str, str, str, str]]) -> GLib.Variant:
            return GLib.Variant.new_tuple(GLib.Variant("s", pid), diags_variant(diags))
        clean = "".join(ch for ch in (name or "") if ord(ch) >= 32 and ord(ch) != 127).strip()[:128]
        if not clean:
            d = self.diag("parse", "error", "profile", self.loc(lang, ("Profile name is empty.", "Имя профиля пустое.")))
            return reply("", [d])
        trigs = parse_triggers_in(triggers_raw)
        if len(trigs) > 16:
            d = self.diag("bad-trigger", "error", "profile", self.loc(lang, ("Too many triggers.", "Слишком много условий.")))
            return reply("", [d])
        for t in trigs:
            if t.get("kind") not in ("app", "window", "context", "site"):
                d = self.diag("bad-trigger", "error", "profile",
                              self.loc(lang, ("Unknown trigger kind.", "Неизвестный тип условия.")))
                return reply("", [d])
        slug = re.sub(r"[^a-z0-9]+", "-", clean.lower()).strip("-")[:24] or "profile"
        self._counter += 1
        pid = "%s-%08x" % (slug, 0x1A2B0000 + self._counter)
        while any(p["id"] == pid for p in self.profiles):
            self._counter += 1
            pid = "%s-%08x" % (slug, 0x1A2B0000 + self._counter)
        self.profiles.append({
            "id": pid, "name": clean, "kind": "user", "enabled": True, "dirty": False,
            "created": True, "pending_delete": False, "triggers": trigs,
        })
        self.log("Profiles.Create", name=clean, id=pid, triggers=trigs)
        was_dirty = self._is_dirty()
        self.changed(["profiles"])
        if not was_dirty:
            self.props({"Dirty": True})
        diags: list[tuple[str, str, str, str]] = []
        if self.profile_warning:
            diags.append(self.diag(
                "restart-required", "warning", pid,
                self.loc(lang, ("Profile changes take effect after restart.",
                                "Изменения профиля вступят в силу после перезапуска.")),
            ))
        return reply(pid, diags)

    def _find_profile(self, pid: str):
        return next((p for p in self.profiles if p["id"] == pid), None)

    def profiles_rename(self, pid: str, name: str) -> GLib.Variant:
        lang = self.ui_language
        p = self._find_profile(pid)
        if p is None:
            return diags_reply([self.diag("not-found", "error", pid, self.loc(lang, ("Profile not found.", "Профиль не найден.")))])
        if p["kind"] != "user":
            return diags_reply([self.diag("forbidden-layer", "error", pid,
                                            self.loc(lang, ("This profile row is read-only.", "Эта строка профиля доступна только для чтения.")))])
        clean = "".join(ch for ch in (name or "") if ord(ch) >= 32 and ord(ch) != 127).strip()[:128]
        if not clean:
            return diags_reply([self.diag("parse", "error", pid, self.loc(lang, ("Profile name is empty.", "Имя профиля пустое.")))])
        p["name"] = clean
        self.modified_profiles.add(pid)
        self.log("Profiles.Rename", id=pid, name=clean)
        self.changed(["profiles"])
        self.props({"Dirty": True})
        return diags_reply([])

    def profiles_delete(self, pid: str) -> GLib.Variant:
        lang = self.ui_language
        p = self._find_profile(pid)
        if p is None:
            return diags_reply([self.diag("not-found", "error", pid, self.loc(lang, ("Profile not found.", "Профиль не найден.")))])
        if p["kind"] != "user":
            return diags_reply([self.diag("forbidden-layer", "error", pid,
                                            self.loc(lang, ("This profile row is read-only.", "Эта строка профиля доступна только для чтения.")))])
        if p.get("created"):
            self.profiles.remove(p)
        else:
            p["pending_delete"] = True
        self.modified_profiles.add(pid)
        self.log("Profiles.Delete", id=pid)
        self.changed(["profiles"])
        self.props({"Dirty": True})
        return diags_reply([])

    def profiles_set_enabled(self, pid: str, on: bool) -> GLib.Variant:
        lang = self.ui_language
        p = self._find_profile(pid)
        if p is None:
            return diags_reply([self.diag("not-found", "error", pid, self.loc(lang, ("Profile not found.", "Профиль не найден.")))])
        p["enabled"] = bool(on)
        self.modified_profiles.add(pid)
        if p["kind"] != "user":
            gfile = self.file_values.setdefault("global", {})
            current = dict(gfile.get("profiles.rows", {}))
            current.update(self.deltas.get("global", {}).get("profiles.rows", {}))
            current[pid] = bool(on)
            self.deltas.setdefault("global", {})["profiles.rows"] = current
        self.log("Profiles.SetEnabled", id=pid, on=bool(on))
        self.changed(["profiles", "settings"])
        self.props({"Dirty": True})
        return diags_reply([])

    def profiles_pins(self) -> GLib.Variant:
        self.page_delay()
        return GLib.Variant("(a{ss})", (self.pins,))

    def profiles_set_pin(self, app: str, pin: str) -> GLib.Variant:
        lang = self.ui_language
        if not app:
            return diags_reply([self.diag("not-found", "error", "pin", self.loc(lang, ("Unknown application.", "Неизвестное приложение.")))])
        if pin not in ("", "global") and self._find_profile(pin) is None:
            return diags_reply([self.diag("not-found", "error", pin, self.loc(lang, ("Profile not found.", "Профиль не найден.")))])
        if pin == "":
            self.pins.pop(app, None)
        else:
            self.pins[app] = pin
        self.log("Profiles.SetPin", app=app, pin=pin)
        self.changed(["profiles"])
        if self.profile_warning:
            return diags_reply([self.diag(
                "restart-required", "warning", "pin",
                self.loc(self.ui_language, ("Pin changes take effect after restart.",
                                            "Закрепление вступит в силу после перезапуска.")),
            )])
        return diags_reply([])

    def profiles_active(self, ctx: dict[str, str]) -> GLib.Variant:
        ordered = [p for p in self.profiles if p["kind"] != "user"] + [p for p in self.profiles if p["kind"] == "user"]
        active = [GLib.Variant.new_tuple(GLib.Variant("s", p["id"]), GLib.Variant("s", p["name"]))
                  for p in ordered if self._profile_matches(p, ctx)]
        arr = GLib.Variant.new_array(GLib.VariantType.new("(ss)"), active)
        return GLib.Variant.new_tuple(arr)

    # ---- root save / revert / reload ---------------------------------------------------------
    def save(self) -> GLib.Variant:
        lang = self.ui_language
        if self.save_error:
            self.log("Root.Save", error=self.save_error)
            code = self.save_error
            msgs = {
                "disk-changed": ("The file changed on disk; reload before saving.", "Файл изменился на диске; перезагрузите перед сохранением."),
                "newer-schema": ("The file was written by a newer gorca; saving is refused.", "Файл записан более новой версией gorca; сохранение отклонено."),
                "io": ("Writing the file failed.", "Не удалось записать файл."),
            }
            pair = msgs.get(code, ("Saving failed.", "Сохранение не удалось."))
            return diags_reply([self.diag(code, "error", "gorca.toml", self.loc(lang, pair))])
        warnings: list[tuple[str, str, str, str]] = []
        restart_paths: list[str] = []
        for target, vals in list(self.deltas.items()):
            for path, val in vals.items():
                row = KEY_BY_PATH.get(path)
                self.file_values.setdefault(target, {})[path] = copy.deepcopy(val)
                if row is not None and row[5] & FLAG_RESTART:
                    restart_paths.append(path)
        for target, keys in list(self.removals.items()):
            for path in keys:
                self.file_values.get(target, {}).pop(path, None)
        if restart_paths:
            warnings.append(self.diag(
                "restart-required", "warning", sorted(set(restart_paths))[0],
                self.loc(lang, ("Takes effect after gorca restarts.", "Вступает в силу после перезапуска gorca.")),
            ))
        self.deltas.clear()
        self.removals.clear()
        self.modified_profiles.clear()
        self.profiles = [p for p in self.profiles if not p.get("pending_delete")]
        for p in self.profiles:
            p["created"] = False
            p["pending_delete"] = False
            p["dirty"] = False
        self.base_profiles = copy.deepcopy(self.profiles)
        new_lang = self.file_values.get("global", {}).get("ui.language", self.ui_language)
        lang_changed = new_lang != self.ui_language
        if lang_changed:
            self.ui_language = new_lang
        self.log("Root.Save", files=list(self.file_values), warnings=[w[0] for w in warnings])
        self.props({"Dirty": False, **({"UiLanguage": self.ui_language} if lang_changed else {})})
        self.changed(["settings", "profiles"])
        if self.save_delay_ms > 0:
            time.sleep(self.save_delay_ms / 1000.0)
        return diags_reply(warnings)

    def revert(self) -> GLib.Variant:
        self.deltas.clear()
        self.removals.clear()
        self.modified_profiles.clear()
        self.profiles = copy.deepcopy(self.base_profiles)
        old_lang = self.ui_language
        self.ui_language = self.file_values.get("global", {}).get("ui.language", self.ui_language)
        self.log("Root.Revert")
        props: dict[str, Any] = {"Dirty": False}
        if old_lang != self.ui_language:
            props["UiLanguage"] = self.ui_language
        self.props(props)
        self.changed(["settings", "profiles"])
        return diags_reply([])

    def reload(self) -> GLib.Variant:
        self.deltas.clear()
        self.removals.clear()
        self.modified_profiles.clear()
        self.profiles = copy.deepcopy(self.base_profiles)
        self.ui_language = self.file_values.get("global", {}).get("ui.language", self.ui_language)
        diags: list[tuple[str, str, str, str]] = []
        if self.reload_warning:
            diags.append(self.diag(
                "bad-key", "warning", "gorca.toml",
                self.loc(self.ui_language, ("Skipped a key that no longer exists.", "Пропущен ключ, которого больше нет.")),
            ))
        self.log("Root.Reload")
        self.props({"Dirty": False, "UiLanguage": self.ui_language})
        self.changed(["settings", "profiles"])
        return diags_reply(diags)

    def set_safe_mode(self, on: bool) -> GLib.Variant:
        self.safe_mode_marker = bool(on)
        self.log("Root.SetSafeMode", on=bool(on))
        lang = self.ui_language
        return diags_reply([self.diag(
            "restart-required", "warning", "safe-mode",
            self.loc(lang, ("Safe mode changes take effect after restart.", "Изменение безопасного режима вступает в силу после перезапуска.")),
        )])

    def diagnostics(self) -> GLib.Variant:
        state = os.environ.get("XDG_STATE_HOME") or os.path.join(os.environ.get("HOME", "/tmp"), ".local/state")
        d = Path(state) / "gorca" / "diag"
        d.mkdir(parents=True, exist_ok=True)
        path = d / ("bundle-%d.tar.zst" % int(time.time() * 1000))
        path.write_bytes(b"")
        self.log("Root.Diagnostics", path=str(path))
        return GLib.Variant("(sa(ssss))", (str(path), []))

    # ---- dictionaries ------------------------------------------------------------------------
    def dictionaries_list(self) -> GLib.Variant:
        self.page_delay()
        rows = []
        for d in self.dicts.values():
            rows.append((d["id"], d["kind"], d["path"], len(self.rules.get(d["id"], [])),
                         bool(d["writable"]), bool(d["active"]), d["diags"]))
        return GLib.Variant("(a(sssubba(ssss)))", (rows,))

    def dictionaries_rules(self, dict_id: str, offset: int, limit: int) -> GLib.Variant:
        self.page_delay()
        if dict_id not in self.dicts:
            raise DBusError("NotFound", "unknown dictionary " + dict_id)
        rules = self.rules.get(dict_id, [])
        page = rules[offset:offset + limit]
        out = [(r["id"], r["match"], r["pattern"], r["replace"], r["case"], r["lang"]) for r in page]
        return GLib.Variant("(a(usssbs)u)", (out, len(rules)))

    def _rule_from_params(self, rule_v: GLib.Variant, lang: str):
        fields: dict[str, Any] = {"match": "word", "pattern": "", "replace": "", "case": False, "lang": ""}
        for key, val in dict_entries(rule_v):
            iv = inner(val)
            if key in ("match", "pattern", "replace", "lang"):
                fields[key] = iv.get_string()
            elif key == "case":
                fields[key] = iv.get_boolean()
        if not fields["pattern"].strip():
            return None, self.diag("parse", "error", fields["match"],
                                   self.loc(lang, ("The rule pattern is empty.", "Шаблон правила пуст.")))
        if len(fields["pattern"]) > 1024 or len(fields["replace"]) > 1024:
            return None, self.diag("range", "error", fields["match"],
                                   self.loc(lang, ("The rule is too long.", "Правило слишком длинное.")))
        if fields["pattern"] == "silence-guard-test":
            return None, self.diag("silence-guard", "error", fields["pattern"],
                                   self.loc(lang, ("The rule would silence speech.", "Правило отключило бы речь.")))
        return fields, None

    def dictionaries_put_rule(self, dict_id: str, rule_v: GLib.Variant) -> GLib.Variant:
        lang = self.ui_language
        if dict_id not in self.dicts:
            raise DBusError("NotFound", "unknown dictionary " + dict_id)
        if not self.dicts[dict_id]["writable"]:
            return GLib.Variant("(ua(ssss))", (0, [self.diag("read-only", "error", dict_id,
                                                              self.loc(lang, ("This dictionary is read-only.", "Этот словарь доступен только для чтения.")))]))
        fields, d = self._rule_from_params(rule_v, lang)
        if d is not None:
            return GLib.Variant("(ua(ssss))", (0, [d]))
        self._rule_id += 1
        rule = {"id": self._rule_id, **fields}
        self.rules.setdefault(dict_id, []).append(rule)
        self.log("Dictionaries.PutRule", id=dict_id, rule_id=rule["id"], pattern=fields["pattern"])
        self.changed(["dictionaries"])
        return GLib.Variant("(ua(ssss))", (rule["id"], []))

    def dictionaries_delete_rule(self, dict_id: str, rule_id: int) -> GLib.Variant:
        lang = self.ui_language
        if dict_id not in self.dicts:
            raise DBusError("NotFound", "unknown dictionary " + dict_id)
        if not self.dicts[dict_id]["writable"]:
            return diags_reply([self.diag("read-only", "error", dict_id,
                                            self.loc(lang, ("This dictionary is read-only.", "Этот словарь доступен только для чтения.")))])
        rules = self.rules.get(dict_id, [])
        for i, r in enumerate(rules):
            if r["id"] == rule_id:
                del rules[i]
                self.log("Dictionaries.DeleteRule", id=dict_id, rule_id=rule_id)
                self.changed(["dictionaries"])
                return diags_reply([])
        return diags_reply([self.diag("not-found", "error", str(rule_id),
                                        self.loc(lang, ("Rule not found.", "Правило не найдено.")))])

    def dictionaries_import(self, dict_id: str, fmt: str, data: bytes) -> GLib.Variant:
        lang = self.ui_language
        if dict_id not in self.dicts:
            raise DBusError("NotFound", "unknown dictionary " + dict_id)
        if not self.dicts[dict_id]["writable"]:
            return GLib.Variant("(buua(ssss))", (False, 0, 0, [self.diag("read-only", "error", dict_id,
                                                                          self.loc(lang, ("This dictionary is read-only.", "Этот словарь доступен только для чтения.")))]))
        if fmt not in ("nvda", "orca"):
            return GLib.Variant("(buua(ssss))", (False, 0, 0, [self.diag("parse", "error", fmt,
                                                                          self.loc(lang, ("Unknown import format.", "Неизвестный формат импорта.")))]))
        text = data.decode("utf-8", "replace")
        imported = skipped = 0
        new_rules = []
        for raw in text.splitlines():
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 2 or not parts[0]:
                skipped += 1
                continue
            new_rules.append({"match": "word", "pattern": parts[0], "replace": parts[1],
                              "case": False, "lang": parts[2] if len(parts) > 2 else ""})
            imported += 1
        for r in new_rules:
            self._rule_id += 1
            self.rules.setdefault(dict_id, []).append({"id": self._rule_id, **r})
        self.log("Dictionaries.Import", id=dict_id, format=fmt, imported=imported, skipped=skipped)
        if imported:
            self.changed(["dictionaries"])
        return GLib.Variant("(buua(ssss))", (True, imported, skipped, []))

    def dictionaries_export(self, dict_id: str, fmt: str) -> bytes:
        if dict_id not in self.dicts:
            raise DBusError("NotFound", "unknown dictionary " + dict_id)
        if fmt not in ("nvda", "orca"):
            raise DBusError("Invalid", "unknown export format " + fmt)
        lines = []
        for r in self.rules.get(dict_id, []):
            lines.append("%s\t%s\t%s" % (r["pattern"], r["replace"], r["lang"]))
        data = ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")
        self.log("Dictionaries.Export", id=dict_id, format=fmt, rules=len(lines))
        return data

    def dictionaries_preview(self, text: str, lang: str, app: str) -> GLib.Variant:
        out = text
        for dict_id in ("default", "temporary"):
            for r in self.rules.get(dict_id, []):
                if r["lang"] and lang and not lang.startswith(r["lang"]):
                    continue
                flags = 0 if r["case"] else re.IGNORECASE
                try:
                    out = re.sub(re.escape(r["pattern"]), r["replace"], out, flags=flags)
                except re.error:
                    pass
        self.log("Dictionaries.Preview", length=len(text), lang=lang, app=app)
        return GLib.Variant("(s)", (out,))

    # ---- symbols -----------------------------------------------------------------------------
    def symbols_list(self) -> GLib.Variant:
        self.page_delay()
        rows = []
        for s in self.symbols.values():
            rows.append((s["tag"], s["path"], len(self.sym_rules.get(s["tag"], [])),
                         bool(s["writable"]), bool(s["shipped"])))
        return GLib.Variant("(a(ssubb))", (rows,))

    def symbols_rules(self, tag: str, offset: int, limit: int) -> GLib.Variant:
        self.page_delay()
        if tag not in self.symbols:
            raise DBusError("NotFound", "unknown symbol table " + tag)
        rules = self.sym_rules.get(tag, [])
        page = rules[offset:offset + limit]
        out = [(r["id"], r["key"], r["name"], r["level"], r["preserve"]) for r in page]
        return GLib.Variant("(a(ussss)u)", (out, len(rules)))

    def symbols_put_rule(self, tag: str, rule_v: GLib.Variant) -> GLib.Variant:
        lang = self.ui_language
        if tag not in self.symbols:
            raise DBusError("NotFound", "unknown symbol table " + tag)
        if not self.symbols[tag]["writable"]:
            return GLib.Variant("(ua(ssss))", (0, [self.diag("read-only", "error", tag,
                                                              self.loc(lang, ("This symbol table is read-only.", "Эта таблица символов доступна только для чтения.")))]))
        fields = {"key": "", "name": "", "level": "all", "preserve": "none"}
        for key, val in dict_entries(rule_v):
            iv = inner(val)
            if key in fields:
                fields[key] = iv.get_string()
        if not fields["key"] or not fields["name"]:
            return GLib.Variant("(ua(ssss))", (0, [self.diag("parse", "error", tag,
                                                              self.loc(lang, ("A symbol rule needs a key and a name.", "Правилу символа нужны клавиша и название.")))]))
        self._sym_id += 1
        rule = {"id": self._sym_id, **fields}
        self.sym_rules.setdefault(tag, []).append(rule)
        self.log("Symbols.PutRule", tag=tag, rule_id=rule["id"], key=fields["key"])
        self.changed(["symbols"])
        return GLib.Variant("(ua(ssss))", (rule["id"], []))

    def symbols_delete_rule(self, tag: str, rule_id: int) -> GLib.Variant:
        lang = self.ui_language
        if tag not in self.symbols:
            raise DBusError("NotFound", "unknown symbol table " + tag)
        if not self.symbols[tag]["writable"]:
            return diags_reply([self.diag("read-only", "error", tag,
                                            self.loc(lang, ("This symbol table is read-only.", "Эта таблица символов доступна только для чтения.")))])
        rules = self.sym_rules.get(tag, [])
        for i, r in enumerate(rules):
            if r["id"] == rule_id:
                del rules[i]
                self.log("Symbols.DeleteRule", tag=tag, rule_id=rule_id)
                self.changed(["symbols"])
                return diags_reply([])
        return diags_reply([self.diag("not-found", "error", str(rule_id),
                                        self.loc(lang, ("Symbol rule not found.", "Правило символа не найдено.")))])

    def symbols_import(self, tag: str, fmt: str, data: bytes) -> GLib.Variant:
        lang = self.ui_language
        if tag not in self.symbols:
            raise DBusError("NotFound", "unknown symbol table " + tag)
        if not self.symbols[tag]["writable"]:
            return GLib.Variant("(buua(ssss))", (False, 0, 0, [self.diag("read-only", "error", tag,
                                                                          self.loc(lang, ("This symbol table is read-only.", "Эта таблица символов доступна только для чтения.")))]))
        text = data.decode("utf-8", "replace")
        imported = skipped = 0
        for raw in text.splitlines():
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 2 or not parts[0]:
                skipped += 1
                continue
            self._sym_id += 1
            self.sym_rules.setdefault(tag, []).append({
                "id": self._sym_id, "key": parts[0], "name": parts[1],
                "level": parts[2] if len(parts) > 2 else "all",
                "preserve": parts[3] if len(parts) > 3 else "none",
            })
            imported += 1
        self.log("Symbols.Import", tag=tag, format=fmt, imported=imported, skipped=skipped)
        if imported:
            self.changed(["symbols"])
        return GLib.Variant("(buua(ssss))", (True, imported, skipped, []))

    # ---- speech ------------------------------------------------------------------------------
    def speech_voices(self, lang: str, offset: int, limit: int) -> GLib.Variant:
        if self._voices_calls == 0 and self.voices_delay_once_ms > 0:
            self._voices_calls += 1
            time.sleep(self.voices_delay_once_ms / 1000.0)
        self._voices_calls += 1
        self.page_delay()
        norm = (lang or "").lower().split("-")[0]
        voices = [v for v in self.voices if not norm or v["language"].lower().startswith(norm)]
        page = voices[offset:offset + limit]
        rows = [(v["name"], v["language"], v["variant"], v["source"]) for v in page]
        self.log("Speech.Voices", lang=lang, offset=offset, limit=limit, total=len(voices))
        return GLib.Variant("(a(ssss)ub)", (rows, len(voices), True))

    def speech_preview_voice(self, voice: str, text: str) -> GLib.Variant:
        lang = self.ui_language
        if len(text) > 256:
            return diags_reply([self.diag("range", "error", "speech.voice",
                                            self.loc(lang, ("Preview text is too long.", "Текст для проверки слишком длинный.")))])
        if voice == "silent":
            return diags_reply([self.diag("speech-off", "error", "speech.voice",
                                            self.loc(lang, ("Speech is muted.", "Речь отключена.")))])
        self.log("Speech.PreviewVoice", voice=voice, text=text)
        return diags_reply([])

    def speech_cues(self) -> GLib.Variant:
        self.page_delay()
        li = lang_idx(self.ui_language)
        rows = [(cid, name, pair[li], audible) for cid, name, pair, audible in self.cues]
        return GLib.Variant("(a(sssb))", (rows,))

    def speech_play_cue(self, cue_id: str) -> GLib.Variant:
        self.log("Speech.PlayCue", id=cue_id)
        if cue_id not in [c[0] for c in self.cues]:
            return diags_reply([self.diag("not-found", "error", cue_id,
                                            self.loc(self.ui_language, ("Unknown cue.", "Неизвестный сигнал.")))])
        return diags_reply([])

    def open_speech_viewer(self) -> socket.socket:
        if self.viewer_count >= 4:
            raise DBusError("Busy", "too many speech viewers")
        srv, cli = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        self.viewer_count += 1
        self.viewer_sockets.append(srv)
        self.log("Speech.OpenSpeechViewer", viewers=self.viewer_count)
        lang = self.ui_language
        sample = "Пример вывода просмотра речи" if lang == "ru" else "Speech viewer sample output"
        events = [
            {"v": 1, "t": int(time.time() * 1000), "type": "speak", "id": 1, "epoch": 1,
             "prio": "notification", "lang": lang, "text": sample},
            {"v": 1, "t": int(time.time() * 1000), "type": "cue", "cue": "mode", "audible": True},
            {"v": 1, "t": int(time.time() * 1000), "type": "stop", "scope": "all"},
        ]

        def writer():
            try:
                for ev in events:
                    time.sleep(0.12)
                    srv.sendall((json.dumps(ev, ensure_ascii=False) + "\n").encode("utf-8"))
                while True:
                    data = srv.recv(1024)
                    if not data:
                        break
            except OSError:
                pass
            finally:
                try:
                    srv.close()
                except OSError:
                    pass
                self.viewer_count = max(0, self.viewer_count - 1)

        threading.Thread(target=writer, daemon=True).start()
        return cli

    # ---- commands ----------------------------------------------------------------------------
    def commands_list(self, lang: str, app: str) -> GLib.Variant:
        self.page_delay()
        li = lang_idx(lang)
        rows = [(c["name"], c["chord"], c["help"][li], c["available"], c["overridden"]) for c in self.commands]
        return GLib.Variant("(a(sssbb))", (rows,))

    def _find_cmd(self, name: str):
        return next((c for c in self.commands if c["name"] == name), None)

    def commands_bind(self, ctx: str, chord: str, cmd: str) -> GLib.Variant:
        lang = self.ui_language
        if ctx not in ("global", "focus", "browse", "review"):
            return diags_reply([self.diag("bad-chord", "error", ctx,
                                            self.loc(lang, ("Unknown keymap context.", "Неизвестный контекст клавиатуры.")))])
        if not chord or len(chord) > 128:
            return diags_reply([self.diag("bad-chord", "error", chord,
                                            self.loc(lang, ("The chord is not valid.", "Сочетание клавиш недопустимо.")))])
        target = self._find_cmd(cmd)
        if target is None:
            return diags_reply([self.diag("not-found", "error", cmd,
                                            self.loc(lang, ("Unknown command.", "Неизвестная команда.")))])
        for c in self.commands:
            if c is not target and c["chord"] == chord and chord != "none":
                return diags_reply([self.diag("chord-conflict", "error", chord,
                                                self.loc(lang, ("The chord is already bound to %s.", "Сочетание уже назначено команде %s.") % c["name"]))])
        target["chord"] = chord
        target["overridden"] = True
        diags: list[tuple[str, str, str, str]] = []
        if chord.lower().startswith("super") or "super+" in chord.lower():
            diags.append(self.diag("shell-conflict", "warning", chord,
                                   self.loc(lang, ("The Shell may already use this chord.", "Оболочка может уже использовать это сочетание."))))
        self.log("Commands.Bind", ctx=ctx, chord=chord, cmd=cmd)
        self.changed(["commands"])
        return diags_reply(diags)

    def commands_unbind(self, ctx: str, chord: str) -> GLib.Variant:
        lang = self.ui_language
        if ctx not in ("global", "focus", "browse", "review"):
            return diags_reply([self.diag("bad-chord", "error", ctx,
                                            self.loc(lang, ("Unknown keymap context.", "Неизвестный контекст клавиатуры.")))])
        target = next((c for c in self.commands if c["chord"] == chord and chord != "none"), None)
        if target is None:
            return diags_reply([self.diag("not-found", "error", chord,
                                            self.loc(lang, ("No command uses this chord.", "Ни одна команда не использует это сочетание.")))])
        target["chord"] = "none"
        target["overridden"] = True
        self.log("Commands.Unbind", ctx=ctx, chord=chord)
        self.changed(["commands"])
        return diags_reply([])

    # ---- extensions --------------------------------------------------------------------------
    def _disabled_exts(self) -> list[str]:
        gvals = self._row_values("global")
        return list(gvals.get("extensions.disabled", []))

    def extensions_list(self) -> GLib.Variant:
        self.page_delay()
        disabled = self._disabled_exts()
        rows = []
        for e in self.extensions:
            enabled = bool(e["enabled"])
            running = bool(e["running"])
            if e["kind"] == "extension" and e["id"] in disabled:
                enabled = False
                running = False
            rows.append((e["id"], e["name"], e["version"], e["kind"], enabled, running, e["diags"]))
        return GLib.Variant("(a(ssssbba(ssss)))", (rows,))

    def extensions_set_enabled(self, ext_id: str, on: bool) -> GLib.Variant:
        lang = self.ui_language
        ext = next((e for e in self.extensions if e["id"] == ext_id), None)
        if ext is None:
            return diags_reply([self.diag("not-found", "error", ext_id,
                                            self.loc(lang, ("Extension not found.", "Расширение не найдено.")))])
        if ext["kind"] == "plugin":
            return diags_reply([self.diag(
                "forbidden-layer", "error", ext_id,
                self.loc(lang, ("Plugins are enabled or disabled with gorca plugin.", "Плагинами управляет команда gorca plugin.")),
            )])
        current = self._disabled_exts()
        if on:
            current = [x for x in current if x != ext_id]
        elif ext_id not in current:
            current.append(ext_id)
        self.deltas.setdefault("global", {})["extensions.disabled"] = current
        self.log("Extensions.SetEnabled", id=ext_id, on=bool(on))
        self.changed(["extensions", "settings"])
        self.props({"Dirty": True})
        return diags_reply([self.diag(
            "restart-required", "warning", "extensions.disabled",
            self.loc(lang, ("Takes effect after gorca restarts.", "Вступает в силу после перезапуска gorca.")),
        )])


# ---- D-Bus server ---------------------------------------------------------------------------
ROOT_PROP_TYPES = {"Version": "u", "UiLanguage": "s", "SafeMode": "b", "Dirty": "b"}


def a_str(params: GLib.Variant, i: int) -> str:
    return params.get_child_value(i).get_string()


def a_u32(params: GLib.Variant, i: int) -> int:
    return int(params.get_child_value(i).get_uint32())


def a_bool(params: GLib.Variant, i: int) -> bool:
    return params.get_child_value(i).get_boolean()


def a_i32(params: GLib.Variant, i: int) -> int:
    return int(params.get_child_value(i).get_int32())


def a_ctx(params: GLib.Variant, i: int) -> dict[str, str]:
    out: dict[str, str] = {}
    for key, val in dict_entries(params.get_child_value(i)):
        iv = inner(val)
        if iv.get_type_string() != "s":
            raise DBusError("Invalid", "ctx value must be a string")
        out[key] = iv.get_string()
    return out


class Server:
    def __init__(self, state: FakeState, restart_exit: bool = True) -> None:
        self.state = state
        self.restart_exit = restart_exit
        self.exit_code = 0
        self.conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        if self.conn is None:
            raise SystemExit("fake_control: no session bus")
        text = XML_PATH.read_text(encoding="utf-8")
        node = Gio.DBusNodeInfo.new_for_xml(text)
        self.ifaces = {i.name: i for i in node.interfaces}
        state.log_path = getattr(state, "log_path", None)
        state.hooks["changed"] = self._emit_changed
        state.hooks["props"] = self._emit_props
        self.loop = GLib.MainLoop()
        self._register()

    def _register(self) -> None:
        for iface_name, iface in self.ifaces.items():
            if iface_name == NAME:
                self.conn.register_object(PATH, iface, self._on_method_call, self._on_get_prop, None)
            else:
                self.conn.register_object(PATH, iface, self._on_method_call, None, None)

    def _on_get_prop(self, _conn, _sender, _path, _iface, prop, *_rest):
        st = self.state
        if prop == "Version":
            return GLib.Variant("u", 1)
        if prop == "UiLanguage":
            st.core_delay()
            return GLib.Variant("s", st.ui_language)
        if prop == "SafeMode":
            return GLib.Variant("b", st.safe_mode)
        if prop == "Dirty":
            return GLib.Variant("b", st._is_dirty())
        return None

    def _emit_changed(self, kinds: list[str]) -> None:
        try:
            self.conn.emit_signal(None, PATH, NAME, "Changed", GLib.Variant("(as)", (list(kinds),)))
        except Exception:
            pass

    def _emit_props(self, props: dict[str, Any]) -> None:
        changed: dict[str, GLib.Variant] = {}
        for key, val in props.items():
            ty = ROOT_PROP_TYPES.get(key)
            if ty:
                changed[key] = GLib.Variant(ty, val)
        if not changed:
            return
        try:
            self.conn.emit_signal(
                None, PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                GLib.Variant("(sa{sv}as)", (NAME, changed, [])),
            )
        except Exception:
            pass

    def _read_fd(self, params: GLib.Variant, idx_pos: int, invocation) -> bytes:
        idx = a_i32(params, idx_pos)
        msg = invocation.get_message()
        fl = msg.get_unix_fd_list()
        if fl is None:
            raise DBusError("Invalid", "missing fd list")
        fd = fl.get(idx)
        try:
            chunks: list[bytes] = []
            total = 0
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                chunks.append(chunk)
                total += len(chunk)
                if total > 4 * 1024 * 1024:
                    break
            return b"".join(chunks)
        finally:
            os.close(fd)

    def _reply_fd(self, invocation, reply: GLib.Variant, fd: int) -> None:
        fl = Gio.UnixFDList.new()
        fl.append(fd)
        try:
            invocation.return_value_with_unix_fd_list(reply, fl)
        finally:
            try:
                os.close(fd)
            except OSError:
                pass

    @staticmethod
    def _close_held_fd(fd: int) -> bool:
        try:
            os.close(fd)
        except OSError:
            pass
        return False

    def _handle(self, iface: str, method: str, params: GLib.Variant, invocation, sender: str):
        st = self.state
        short = iface.rsplit(".", 1)[-1] if iface != NAME else "root"
        if short == "root":
            if method == "Ping":
                return GLib.Variant("(u)", (1,))
            if method == "Save":
                return st.save()
            if method == "Revert":
                return st.revert()
            if method == "Reload":
                return st.reload()
            if method == "SetSafeMode":
                return st.set_safe_mode(a_bool(params, 0))
            if method == "Restart":
                st.log("Root.Restart")
                if self.restart_exit:
                    def later():
                        self.exit_code = 75
                        self.loop.quit()
                        return False
                    GLib.timeout_add(120, later)
                return diags_reply([])
            if method == "Diagnostics":
                return st.diagnostics()
        elif short == "Settings":
            if method == "GetSchema":
                return st.get_schema(a_str(params, 0))
            if method == "GetEffective":
                keys = list(params.get_child_value(1).unpack())
                return st.get_effective(a_ctx(params, 0), keys)
            if method == "GetLayer":
                return st.get_layer(a_str(params, 0))
            if method == "Dirty":
                return st.dirty_map()
            if method == "Set":
                target, key = a_str(params, 0), a_str(params, 1)
                raw = params.get_child_value(2)
                if raw.get_type_string() == "v":
                    raw = raw.get_variant()
                # keep the inner variant for type checking: rebuild a variant carrying it
                return st.set_value(target, key, raw)
            if method == "Reset":
                return st.reset(a_str(params, 0), a_str(params, 1))
        elif short == "Profiles":
            if method == "List":
                return st.profiles_list()
            if method == "Create":
                return st.profiles_create(a_str(params, 0), params.get_child_value(1))
            if method == "Rename":
                return st.profiles_rename(a_str(params, 0), a_str(params, 1))
            if method == "Delete":
                return st.profiles_delete(a_str(params, 0))
            if method == "SetEnabled":
                return st.profiles_set_enabled(a_str(params, 0), a_bool(params, 1))
            if method == "Pins":
                return st.profiles_pins()
            if method == "SetPin":
                return st.profiles_set_pin(a_str(params, 0), a_str(params, 1))
            if method == "Active":
                return st.profiles_active(a_ctx(params, 0))
        elif short == "Dictionaries":
            if method == "List":
                return st.dictionaries_list()
            if method == "Rules":
                return st.dictionaries_rules(a_str(params, 0), a_u32(params, 1), a_u32(params, 2))
            if method == "PutRule":
                return st.dictionaries_put_rule(a_str(params, 0), params.get_child_value(1))
            if method == "DeleteRule":
                return st.dictionaries_delete_rule(a_str(params, 0), a_u32(params, 1))
            if method == "Import":
                data = self._read_fd(params, 2, invocation)
                replied = st.dictionaries_import(a_str(params, 0), a_str(params, 1), data)
                return replied
            if method == "Export":
                data = st.dictionaries_export(a_str(params, 0), a_str(params, 1))
                if st.export_stall_ms > 0:
                    # A stalled/malicious daemon can return a pipe/socket fd that never
                    # writes or closes; the client must time out instead of blocking.
                    read_fd, write_fd = os.pipe()
                    GLib.timeout_add(st.export_stall_ms, self._close_held_fd, write_fd)
                    self._reply_fd(invocation, GLib.Variant("(ha(ssss))", (0, [])), read_fd)
                    return None
                fd = os.memfd_create("gorca-fake-export", 0)
                os.write(fd, data)
                os.lseek(fd, 0, os.SEEK_SET)
                self._reply_fd(invocation, GLib.Variant("(ha(ssss))", (0, [])), fd)
                return None
            if method == "Preview":
                return st.dictionaries_preview(a_str(params, 0), a_str(params, 1), a_str(params, 2))
        elif short == "Symbols":
            if method == "List":
                return st.symbols_list()
            if method == "Rules":
                return st.symbols_rules(a_str(params, 0), a_u32(params, 1), a_u32(params, 2))
            if method == "PutRule":
                return st.symbols_put_rule(a_str(params, 0), params.get_child_value(1))
            if method == "DeleteRule":
                return st.symbols_delete_rule(a_str(params, 0), a_u32(params, 1))
            if method == "Import":
                data = self._read_fd(params, 2, invocation)
                return st.symbols_import(a_str(params, 0), a_str(params, 1), data)
        elif short == "Speech":
            if method == "Voices":
                return st.speech_voices(a_str(params, 0), a_u32(params, 1), a_u32(params, 2))
            if method == "PreviewVoice":
                return st.speech_preview_voice(a_str(params, 0), a_str(params, 1))
            if method == "Cues":
                return st.speech_cues()
            if method == "PlayCue":
                return st.speech_play_cue(a_str(params, 0))
            if method == "OpenSpeechViewer":
                cli = st.open_speech_viewer()
                try:
                    fl = Gio.UnixFDList.new()
                    fl.append(cli.fileno())
                    invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), fl)
                finally:
                    cli.close()
                return None
        elif short == "Commands":
            if method == "List":
                return st.commands_list(a_str(params, 0), a_str(params, 1))
            if method == "Bind":
                return st.commands_bind(a_str(params, 0), a_str(params, 1), a_str(params, 2))
            if method == "Unbind":
                return st.commands_unbind(a_str(params, 0), a_str(params, 1))
        elif short == "Extensions":
            if method == "List":
                return st.extensions_list()
            if method == "SetEnabled":
                return st.extensions_set_enabled(a_str(params, 0), a_bool(params, 1))
        raise DBusError("Invalid", "unknown method %s.%s" % (iface, method))

    def _on_method_call(self, conn, sender, object_path, interface_name, method_name, params, invocation):
        try:
            reply = self._handle(interface_name, method_name, params, invocation, sender)
            if reply is not None:
                invocation.return_value(reply)
        except DBusError as exc:
            invocation.return_dbus_error(exc.name, exc.message)
        except Exception as exc:  # pragma: no cover - debugging aid
            traceback.print_exc()
            invocation.return_dbus_error("org.gorca.Control1.Error.Failed", str(exc))

    def run(self) -> int:
        reply = self.conn.call_sync(
            "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
            "RequestName", GLib.Variant("(su)", (NAME, 0)), GLib.VariantType.new("(u)"),
            Gio.DBusCallFlags.NONE, 1000, None,
        )
        result = reply.get_child_value(0).get_uint32()
        if result != 1:
            print("fake_control: RequestName returned %d" % result, file=sys.stderr, flush=True)
            return 1
        print("READY", flush=True)
        self.loop.run()
        for s in self.state.viewer_sockets:
            try:
                s.close()
            except OSError:
                pass
        return self.exit_code


def main() -> int:
    ap = argparse.ArgumentParser(description="Fake org.gorca.Control1 server")
    ap.add_argument("--lang", default="en", choices=["en", "ru"])
    ap.add_argument("--log", default=None)
    ap.add_argument("--save-error", default="", help="inject a Save error code (disk-changed, newer-schema, io)")
    ap.add_argument("--reload-warning", action="store_true")
    ap.add_argument("--safe-mode", action="store_true")
    ap.add_argument("--keep-on-restart", action="store_true")
    ap.add_argument("--save-delay-ms", type=int, default=0)
    ap.add_argument("--profile-warning", action="store_true")
    ap.add_argument("--voices-count", type=int, default=0)
    ap.add_argument("--voices-delay-once-ms", type=int, default=0)
    ap.add_argument("--slow-pages-ms", type=int, default=0)
    ap.add_argument("--slow-core-ms", type=int, default=0)
    ap.add_argument("--export-stall-ms", type=int, default=0)
    args = ap.parse_args()
    state = FakeState(
        args.lang, save_error=args.save_error, reload_warning=args.reload_warning,
        save_delay_ms=args.save_delay_ms, profile_warning=args.profile_warning,
        voices_count=args.voices_count, voices_delay_once_ms=args.voices_delay_once_ms,
        slow_pages_ms=args.slow_pages_ms, slow_core_ms=args.slow_core_ms,
        export_stall_ms=args.export_stall_ms,
    )
    state.safe_mode = args.safe_mode
    state.log_path = args.log
    server = Server(state, restart_exit=not args.keep_on_restart)
    return server.run()


if __name__ == "__main__":
    sys.exit(main())
