#!/usr/bin/python3
"""The M16 terminal corpus: scenarios run against a real VTE by `m16_probe.py`.

Each scenario is a small scripted session in a fresh terminal and a fresh shell home. The
scenario function drives keys through `m16_vte.Rig`; markers and snapshots become the JSONL
recording that `extensions/ext-vte/tests/m16_replay.rs` replays through the terminal policy.
The `check` functions verify the real terminal's ground truth (GetText, caret offsets, prompts,
menus) and return observations for the report.
"""
import unicodedata

WIDE = "echo 日本😀éمرحبا"


def _snap(r, name):
    r.snapshot(name)
    return r.snaps.get(name)


def _line0(r, name):
    s = r.snaps.get(name)
    return s["text"].split("\n")[0] if s else ""


def _cursor_line(r, name):
    """The screen row the caret is on in snapshot `name`."""
    s = r.snaps.get(name)
    if not s:
        return ""
    pos = 0
    for line in s["text"].split("\n"):
        if s["caret"] <= pos + len(line):
            return line
        pos += len(line) + 1
    return ""


def _type_wide(r, text, gap=0.12):
    for c in text:
        if ord(c) < 128:
            r.press(" " if c == " " else c, gap if c != " " else 0.2)
        else:
            r.ctrl_shift_u(ord(c), gap)


# ---- bash ------------------------------------------------------------------------------------

def run_bash_wide(r):
    r.marker("type echo")
    r.type_ascii("echo ", 0.07)
    r.marker("type cjk")
    for cp in (0x65E5, 0x672C):
        r.ctrl_shift_u(cp, 0.18)
    r.pump(0.3)
    _snap(r, "cjk")
    r.marker("type emoji")
    r.ctrl_shift_u(0x1F600, 0.2)
    r.pump(0.3)
    _snap(r, "emoji")
    r.marker("type combining")
    r.press("e", 0.12)
    r.ctrl_shift_u(0x0301, 0.2)
    r.pump(0.3)
    _snap(r, "combining")
    r.marker("type rtl")
    for cp in (0x0645, 0x0631, 0x062D, 0x0628, 0x0627):
        r.ctrl_shift_u(cp, 0.15)
    r.pump(0.4)
    _snap(r, "rtl")
    r.marker("left over rtl")
    r.press("left", 0.25)
    _snap(r, "left1")
    r.marker("left over emoji")
    r.press("left", 0.25)
    r.press("left", 0.25)
    r.press("left", 0.25)
    r.press("left", 0.25)
    r.press("left", 0.25)
    _snap(r, "left6")
    r.marker("home end")
    r.press("home", 0.25)
    _snap(r, "home")
    r.press("end", 0.25)
    _snap(r, "end")
    r.marker("backspace delete")
    r.press("backspace", 0.3)
    _snap(r, "backspace")
    r.press("delete", 0.3)
    _snap(r, "delete")
    r.marker("enter")
    r.press("enter", 0.9)
    r.pump(0.4)
    _snap(r, "output")


def check_bash_wide(r):
    s = r.snaps
    out = []
    out.append(("cjk in GetText", "日本" in s["cjk"]["text"], ""))
    out.append(("caret scalar after cjk", s["cjk"]["caret"] == 2 + 5 + 2, s["cjk"]["caret"]))
    out.append(("emoji in GetText", "😀" in s["emoji"]["text"], ""))
    out.append(("caret scalar after emoji", s["emoji"]["caret"] == 2 + 5 + 2 + 1, s["emoji"]["caret"]))
    out.append(("combining mark in GetText", "é" in s["combining"]["text"], ""))
    out.append(("caret scalar after combining", s["combining"]["caret"] == 2 + 5 + 2 + 1 + 2, s["combining"]["caret"]))
    out.append(("rtl in GetText", "مرحبا" in s["rtl"]["text"], ""))
    out.append(("caret scalar after rtl", s["rtl"]["caret"] == 2 + 5 + 2 + 1 + 2 + 5, s["rtl"]["caret"]))
    out.append(("enter runs command", "日本😀" in s["output"]["text"].split("\n")[1], s["output"]["text"].split("\n")[1]))
    return out


# ---- zsh -------------------------------------------------------------------------------------

ZSH_PLAIN = (
    "autoload -Uz compinit && compinit -u\n"
    "bindkey '^[[1;5D' backward-word\n"
    "bindkey '^[[1;5C' forward-word\n"
    "PROMPT='u@h %# '\n"
)
ZSH_COMB = "setopt combining_chars\nPROMPT='u@h %# '\n"
ZSH_COLOR_RPROMPT = (
    "PROMPT='%F{green}%n@%h%f:%F{blue}%~%f %# '\n"
    "RPROMPT='%F{yellow}[12:34]%f'\n"
)
ZSH_OHMY = "PROMPT='%F{blue}%1~%f %B%F{green}➜%f%b '\n"
ZSH_MENU = (
    "autoload -Uz compinit && compinit -u\n"
    "zstyle ':completion:*' menu select\n"
    "PROMPT='u@h %# '\n"
)


def run_zsh_default_prompt(r):
    r.marker("type")
    r.type_ascii("echo hi", 0.08)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("enter")
    r.press("enter", 0.8)
    _snap(r, "entered")
    r.marker("up")
    r.press("up", 0.5)
    _snap(r, "up")
    r.marker("down")
    r.press("down", 0.5)
    _snap(r, "down")


def check_zsh_default_prompt(r):
    s = r.snaps
    out = []
    l0 = _line0(r, "idle")
    out.append(("default zsh prompt is bare marker", l0.rstrip().endswith("%") or l0.rstrip().endswith("#"), repr(l0)))
    out.append(("typed", _line0(r, "typed").endswith("echo hi"), repr(_line0(r, "typed"))))
    out.append(("output", "hi" == s["entered"]["text"].split("\n")[1], repr(s["entered"]["text"].split("\n")[1])))
    out.append(("up recall shows command", _cursor_line(r, "up").endswith("echo hi"), repr(_cursor_line(r, "up"))))
    return out


def run_zsh_prompt_right(r):
    r.marker("type")
    r.type_ascii("echo hi", 0.08)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("enter")
    r.press("enter", 0.8)
    _snap(r, "entered")
    r.marker("up")
    r.press("up", 0.5)
    _snap(r, "up")
    r.marker("edit x")
    r.press("x", 0.3)
    _snap(r, "typed_x")
    r.marker("backspace")
    r.press("backspace", 0.3)
    _snap(r, "erased")
    r.marker("trailing space")
    r.press("ctrl-u", 0.2)
    r.type_ascii("echo a ", 0.07)
    r.press("left", 0.3)
    _snap(r, "trailing_left")


def check_zsh_prompt_right(r):
    s = r.snaps
    out = []
    l0 = _line0(r, "idle")
    out.append(("right prompt in GetText", "[12:34]" in l0 and l0.index("[12:34]") > 50, repr(l0)))
    out.append(("color stripped", "\x1b" not in l0, ""))
    out.append(("recall line has right prompt", "[12:34]" in _cursor_line(r, "up"), repr(_cursor_line(r, "up"))))
    out.append(("trailing space kept", _line0(r, "typed_x") != "" and r.snaps["trailing_left"]["caret"] < r.snaps["typed_x"]["caret"] + 4, r.snaps["trailing_left"]["caret"]))
    return out


def run_zsh_ohmy(r):
    r.marker("type")
    r.type_ascii("echo hi", 0.08)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("enter")
    r.press("enter", 0.8)
    _snap(r, "entered")
    r.marker("up")
    r.press("up", 0.5)
    _snap(r, "up")
    r.marker("edit")
    r.press("x", 0.3)
    _snap(r, "typed_x")
    r.marker("backspace")
    r.press("backspace", 0.3)
    _snap(r, "erased")


def check_zsh_ohmy(r):
    s = r.snaps
    l0 = _line0(r, "idle")
    out = [("oh-my-zsh arrow prompt", "➜ " in l0, repr(l0))]
    out.append(("typed", _line0(r, "typed").endswith("echo hi"), repr(_line0(r, "typed"))))
    out.append(("up recall line", _cursor_line(r, "up").endswith("echo hi"), repr(_cursor_line(r, "up"))))
    return out


def run_zsh_line_edit(r):
    r.marker("type line")
    r.type_ascii("alpha beta gamma", 0.06)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("home")
    r.press("home", 0.25)
    _snap(r, "home")
    r.marker("end")
    r.press("end", 0.25)
    _snap(r, "end")
    r.marker("left")
    r.press("left", 0.25)
    _snap(r, "left")
    r.marker("right")
    r.press("right", 0.25)
    _snap(r, "right")
    r.marker("ctrl-a")
    r.press("ctrl-a", 0.25)
    _snap(r, "ctrl_a")
    r.marker("ctrl-e")
    r.press("ctrl-e", 0.25)
    _snap(r, "ctrl_e")
    r.marker("alt-b")
    r.press("alt-b", 0.3)
    _snap(r, "alt_b")
    r.marker("alt-f")
    r.press("alt-f", 0.3)
    _snap(r, "alt_f")
    r.marker("ctrl-left")
    r.press("ctrl-left", 0.3)
    _snap(r, "ctrl_left")
    r.marker("ctrl-right")
    r.press("ctrl-right", 0.3)
    _snap(r, "ctrl_right")
    r.marker("ctrl-w")
    r.press("ctrl-w", 0.35)
    _snap(r, "ctrl_w")
    r.marker("ctrl-k")
    r.press("ctrl-k", 0.35)
    _snap(r, "ctrl_k")
    r.marker("ctrl-u")
    r.press("ctrl-u", 0.35)
    _snap(r, "ctrl_u")
    r.marker("tab complete")
    r.type_ascii("ec", 0.07)
    r.press("tab", 0.5)
    _snap(r, "tab")
    r.marker("backspace")
    r.press("backspace", 0.3)
    _snap(r, "tab_bs")
    r.marker("enter")
    r.press("enter", 0.8)
    _snap(r, "entered")


def check_zsh_line_edit(r):
    s = r.snaps
    p = 6  # "u@h % " in scalars
    out = []
    out.append(("typed", _line0(r, "typed") == "u@h % alpha beta gamma", repr(_line0(r, "typed"))))
    out.append(("home at command start", s["home"]["caret"] == p, s["home"]["caret"]))
    out.append(("end at command end", s["end"]["caret"] == p + len("alpha beta gamma"), s["end"]["caret"]))
    out.append(("left one scalar", s["left"]["caret"] == p + len("alpha beta gamma") - 1, s["left"]["caret"]))
    out.append(("ctrl-a", s["ctrl_a"]["caret"] == p, s["ctrl_a"]["caret"]))
    out.append(("ctrl-e", s["ctrl_e"]["caret"] == p + len("alpha beta gamma"), s["ctrl_e"]["caret"]))
    out.append(("alt-b to last word", s["alt_b"]["caret"] == p + len("alpha beta "), s["alt_b"]["caret"]))
    out.append(("ctrl-w removed gamma", _line0(r, "ctrl_w").rstrip() == "u@h % alpha beta", repr(_line0(r, "ctrl_w"))))
    out.append(("ctrl-k removed nothing past end/tail", _line0(r, "ctrl_k").rstrip() == "u@h % alpha beta", repr(_line0(r, "ctrl_k"))))
    out.append(("ctrl-u cleared line", _line0(r, "ctrl_u").rstrip() == "u@h %", repr(_line0(r, "ctrl_u"))))
    out.append(("tab completed echo", _line0(r, "tab").rstrip().endswith("echo"), repr(_line0(r, "tab"))))
    out.append(("enter ran edited buffer", s["entered"]["text"].split("\n")[1] != "", repr(s["entered"]["text"].split("\n")[:3])))
    return out


def run_zsh_completion(r):
    r.marker("type")
    r.type_ascii("ls /usr/bin/b", 0.06)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("tab list")
    r.press("tab", 0.7)
    _snap(r, "tab1")
    r.marker("tab select")
    r.press("tab", 0.7)
    _snap(r, "tab2")
    r.marker("down")
    r.press("down", 0.4)
    _snap(r, "down1")
    r.marker("down2")
    r.press("down", 0.4)
    _snap(r, "down2")
    r.marker("enter accept")
    r.press("enter", 0.6)
    _snap(r, "accept")
    r.marker("ctrl-c")
    r.press("ctrl-c", 0.4)
    _snap(r, "cancelled")


def check_zsh_completion(r):
    s = r.snaps
    out = []
    out.append(("tab list candidate rows", "b2sum*" in s["tab1"]["text"] and "base32*" in s["tab1"]["text"], ""))
    out.append(("tab2 selects b2sum", _line0(r, "tab2").endswith("ls /usr/bin/b2sum"), repr(_line0(r, "tab2"))))
    out.append(("down selects base32", _line0(r, "down1").endswith("ls /usr/bin/base32"), repr(_line0(r, "down1"))))
    out.append(("down2 selects base64", _line0(r, "down2").endswith("ls /usr/bin/base64"), repr(_line0(r, "down2"))))
    out.append(("enter accepts selection", _line0(r, "accept").endswith("ls /usr/bin/base64 "), repr(_line0(r, "accept"))))
    out.append(("ctrl-c returns prompt", len(_line0(r, "cancelled")) < 20 or _line0(r, "cancelled").startswith("u@h %"), repr(_line0(r, "cancelled"))))
    return out


def run_zsh_history_multiline(r):
    r.marker("type one")
    r.type_ascii("echo one", 0.06)
    r.marker("enter one")
    r.press("enter", 0.8)
    r.marker("type two")
    r.type_ascii("echo two", 0.06)
    r.marker("enter two")
    r.press("enter", 0.8)
    _snap(r, "after_two")
    r.marker("up1")
    r.press("up", 0.5)
    _snap(r, "up1")
    r.marker("up2")
    r.press("up", 0.5)
    _snap(r, "up2")
    r.marker("down")
    r.press("down", 0.5)
    _snap(r, "down")
    r.marker("ctrl-r")
    r.press("ctrl-r", 0.6)
    _snap(r, "ctrl_r")
    r.marker("search type")
    r.type_ascii("two", 0.1)
    r.pump(0.3)
    _snap(r, "search_two")
    r.marker("search enter")
    r.press("enter", 0.8)
    _snap(r, "search_entered")
    r.press("enter", 0.8)
    _snap(r, "search_ran")
    r.marker("multiline quote")
    r.type_ascii("echo \"foo", 0.07)
    r.press("enter", 0.5)
    _snap(r, "cont")
    r.marker("multiline second")
    r.type_ascii("bar\"", 0.07)
    r.press("enter", 0.8)
    _snap(r, "ml_out")
    r.marker("multiline up")
    r.press("up", 0.5)
    _snap(r, "ml_up")
    r.marker("multiline esc")
    r.press("ctrl-c", 0.4)
    _snap(r, "ml_cancelled")
    r.marker("multiline backslash")
    r.type_ascii("echo a \\", 0.07)
    r.press("enter", 0.5)
    _snap(r, "bs_cont")
    r.type_ascii("b", 0.07)
    r.marker("backslash ctrl-c")
    r.press("ctrl-c", 0.4)
    _snap(r, "bs_cancelled")


def check_zsh_history_multiline(r):
    s = r.snaps
    out = []
    out.append(("history up1 two", _cursor_line(r, "up1").endswith("echo two"), repr(_cursor_line(r, "up1"))))
    out.append(("history up2 one", _cursor_line(r, "up2").endswith("echo one"), repr(_cursor_line(r, "up2"))))
    out.append(("history down two", _cursor_line(r, "down").endswith("echo two"), repr(_cursor_line(r, "down"))))
    out.append(("ctrl-r search UI", "bck-i-search" in s["search_two"]["text"], repr(s["search_two"]["text"].split("\n")[-2:])))
    out.append(("dquote continuation", "dquote>" in s["cont"]["text"], repr(s["cont"]["text"].split("\n")[:4])))
    out.append(("multiline output foo bar", "foo\nbar" in s["ml_out"]["text"], ""))
    tail = [x for x in s["ml_up"]["text"].split("\n") if x][-3:]
    out.append(("multiline recall shows both rows", any('echo "foo' in x for x in tail) and any(x.rstrip().endswith('bar"') for x in tail), repr(tail)))
    out.append(("ctrl-c cancels continuation", "dquote>" in s["ml_cancelled"]["text"] and _cursor_line(r, "ml_cancelled").strip() == "u@h %", repr(_cursor_line(r, "ml_cancelled"))))
    out.append(("backslash continuation", "> " in s["bs_cont"]["text"], repr(s["bs_cont"]["text"].split("\n")[:6])))
    return out


def run_zsh_wide(r):
    _run_wide(r, "alt-b")


def run_zsh_wide_default_combining(r):
    r.type_ascii("echo ", 0.07)
    r.marker("type combining")
    r.press("e", 0.12)
    r.ctrl_shift_u(0x0301, 0.25)
    r.pump(0.3)
    _snap(r, "combining")
    r.marker("left")
    r.press("left", 0.3)
    _snap(r, "left")
    r.marker("backspace")
    r.press("backspace", 0.3)
    _snap(r, "backspace")


def check_zsh_wide_default_combining(r):
    s = r.snaps
    line = _line0(r, "combining")
    out = [("zsh shows <0301> placeholder", "<0301>" in line, repr(line))]
    out.append(("caret after placeholder (6 scalars)", s["combining"]["caret"] == 6 + 5 + 1 + 6, s["combining"]["caret"]))
    out.append(("left skips placeholder", s["left"]["caret"] == 6 + 5 + 1, s["left"]["caret"]))
    return out


def _run_wide(r, word_key="alt-b"):
    r.marker("type echo")
    r.type_ascii("echo ", 0.07)
    r.pump(0.3)
    _snap(r, "prefix")
    r.marker("type cjk")
    for cp in (0x65E5, 0x672C):
        r.ctrl_shift_u(cp, 0.18)
    r.pump(0.3)
    _snap(r, "cjk")
    r.marker("type emoji")
    r.ctrl_shift_u(0x1F600, 0.2)
    r.pump(0.3)
    _snap(r, "emoji")
    r.marker("type combining")
    r.press("e", 0.12)
    r.ctrl_shift_u(0x0301, 0.2)
    r.pump(0.3)
    _snap(r, "combining")
    r.marker("type rtl")
    for cp in (0x0645, 0x0631, 0x062D, 0x0628, 0x0627):
        r.ctrl_shift_u(cp, 0.15)
    r.pump(0.4)
    _snap(r, "rtl")
    r.marker("left")
    r.press("left", 0.3)
    _snap(r, "left1")
    r.marker("left2")
    r.press("left", 0.3)
    _snap(r, "left2")
    r.marker("left through emoji")
    for _ in range(5):
        r.press("left", 0.25)
    _snap(r, "left7")
    r.marker("right")
    r.press("right", 0.3)
    _snap(r, "right1")
    r.marker("word-left")
    r.press(word_key, 0.3)
    _snap(r, "word_left")
    r.marker("end")
    r.press("end", 0.3)
    _snap(r, "end")
    r.marker("backspace")
    r.press("backspace", 0.35)
    _snap(r, "backspace")
    r.marker("delete")
    r.press("delete", 0.35)
    _snap(r, "delete")
    r.marker("enter")
    r.press("enter", 0.9)
    r.pump(0.4)
    _snap(r, "output")


def check_wide(r, prompt_len, combining_in_gettext, comb_extra=None):
    s = r.snaps
    if comb_extra is None:
        comb_extra = 1 if combining_in_gettext else 0
    base = prompt_len + 5 + 2 + 1 + 1  # "echo " + CJK(2) + emoji(1) + "e"
    comb = "e" + chr(0x301)
    out = []
    out.append(("prefix caret", s["prefix"]["caret"] == prompt_len + 5, s["prefix"]["caret"]))
    out.append(("cjk in GetText", "日本" in s["cjk"]["text"], ""))
    out.append(("caret after cjk", s["cjk"]["caret"] == prompt_len + 5 + 2, s["cjk"]["caret"]))
    out.append(("emoji in GetText", "😀" in s["emoji"]["text"], ""))
    out.append(("caret after emoji", s["emoji"]["caret"] == prompt_len + 5 + 2 + 1, s["emoji"]["caret"]))
    out.append(("combining in GetText", ((comb in s["combining"]["text"]) if combining_in_gettext else (comb not in s["combining"]["text"])), repr(_line0(r, "combining"))))
    out.append(("combining caret", s["combining"]["caret"] == base + comb_extra, s["combining"]["caret"]))
    out.append(("rtl in GetText", "مرحبا" in s["rtl"]["text"], ""))
    out.append(("rtl caret", s["rtl"]["caret"] == base + comb_extra + 5, s["rtl"]["caret"]))
    out.append(("enter output", "日本😀" in s["output"]["text"].split("\n")[1], repr(s["output"]["text"].split("\n")[1])))
    return out

def check_zsh_wide(r):
    return check_wide(r, 6, True, comb_extra=1)


def run_zsh_wide_output(r):
    r.marker("printf wide")
    # printf 'é 日本 😀 🇳🇱 👨‍👩‍👧 مرحبا\n' via UTF-8 octal/hex escapes (ASCII input)
    cmd = ("printf 'e\\314\\201 \\346\\227\\245\\346\\234\\254 \\360\\237\\230\\200 "
           "\\360\\237\\207\\263\\360\\237\\207\\261 \\360\\237\\221\\250\\342\\200\\215"
           "\\360\\237\\221\\251\\342\\200\\215\\360\\237\\221\\247 \\331\\205\\330\\261"
           "\\330\\255\\330\\250\\330\\247\\n'")
    r.type_ascii(cmd, 0.03)
    r.press("enter", 0.9)
    _snap(r, "output")


def check_zsh_wide_output(r):
    text = r.snaps["output"]["text"]
    line = text.split("\n")[1] if len(text.split("\n")) > 1 else ""
    out = []
    out.append(("combining output", "é" in line, repr(line)))
    out.append(("cjk output", "日本" in line, ""))
    out.append(("emoji output", "😀" in line, ""))
    out.append(("flag output", "🇳🇱" in line, ""))
    out.append(("zwj family output", "👨‍👩‍👧" in line, ""))
    out.append(("rtl output", "مرحبا" in line, ""))
    return out


# ---- fish ------------------------------------------------------------------------------------

FISH_NO_AUTO = "function fish_greeting; end; set -g fish_autosuggestion_enabled 0"
FISH_RPROMPT = (
    "function fish_greeting; end; set -g fish_autosuggestion_enabled 0; "
    "function fish_right_prompt; echo -n '[R]'; end"
)


def run_fish_autosuggestion(r):
    r.marker("type e")
    r.press("e", 0.35)
    _snap(r, "e")
    r.marker("type c")
    r.press("c", 0.35)
    _snap(r, "ec")
    r.marker("type ho")
    r.press("h", 0.25)
    r.press("o", 0.35)
    _snap(r, "echo")
    r.marker("space hi")
    r.press(" ", 0.35)
    r.press("h", 0.25)
    r.press("i", 0.35)
    _snap(r, "echo_hi")
    r.marker("enter")
    r.press("enter", 0.9)
    _snap(r, "entered")
    r.marker("up")
    r.press("up", 0.5)
    _snap(r, "up")
    r.marker("down")
    r.press("down", 0.5)
    _snap(r, "down")


def check_fish_autosuggestion(r):
    s = r.snaps
    e = _line0(r, "e")
    typed_part = e[: r.snaps["e"]["caret"]] if len(e) >= r.snaps["e"]["caret"] else e
    out = []
    out.append(("typed prefix in screen", typed_part.endswith("echo e") or typed_part.endswith("> e"), repr(e)))
    out.append(("suggestion text visible after cursor", len(e) > r.snaps["e"]["caret"], repr(e)))
    out.append(("echo hi after typing", _line0(r, "echo_hi").endswith("echo hi"), repr(_line0(r, "echo_hi"))))
    out.append(("enter output hi", "hi" in s["entered"]["text"].split("\n")[1], repr(s["entered"]["text"].split("\n")[:4])))
    out.append(("up recall echo hi", _cursor_line(r, "up").endswith("echo hi"), repr(_cursor_line(r, "up"))))
    return out


def run_fish_completion(r):
    r.marker("type")
    r.type_ascii("ls /usr/bin/b", 0.07)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("tab pager")
    r.press("tab", 0.8)
    _snap(r, "tab1")
    r.marker("tab select")
    r.press("tab", 0.8)
    _snap(r, "tab2")
    r.marker("down")
    r.press("down", 0.5)
    _snap(r, "down")
    r.marker("esc")
    r.press("esc", 0.5)
    _snap(r, "esc")
    r.marker("enter")
    r.press("enter", 0.8)
    _snap(r, "entered")


def check_fish_completion(r):
    s = r.snaps
    out = []
    out.append(("pager rows shown", "b2sum" in s["tab1"]["text"] and "base32" in s["tab1"]["text"] and "…usr/bin/" in s["tab1"]["text"], ""))
    out.append(("tab2 selects b2sum", _line0(r, "tab2").endswith("ls /usr/bin/b2sum "), repr(_line0(r, "tab2"))))
    out.append(("down selects base32", _line0(r, "down").endswith("ls /usr/bin/base32 "), repr(_line0(r, "down"))))
    out.append(("esc closes pager", _line0(r, "esc").endswith("ls /usr/bin/b"), repr(_line0(r, "esc"))))
    out.append(("enter runs ls", len(s["entered"]["text"].split("\n")) > 3, repr(s["entered"]["text"].split("\n")[:4])))
    return out


def run_fish_prompt_right(r):
    r.marker("type")
    r.type_ascii("echo hi", 0.08)
    r.pump(0.3)
    _snap(r, "typed")
    r.marker("enter")
    r.press("enter", 0.8)
    _snap(r, "entered")
    r.marker("up")
    r.press("up", 0.5)
    _snap(r, "up")


def check_fish_prompt_right(r):
    s = r.snaps
    l0 = _line0(r, "idle")
    out = [("right prompt in GetText", "[R]" in l0 and l0.index("[R]") > 50, repr(l0))]
    out.append(("up recall line has right prompt", "[R]" in _cursor_line(r, "up"), repr(_cursor_line(r, "up"))))
    return out


def run_fish_multiline_history(r):
    r.marker("multiline quote")
    r.type_ascii("echo \"foo", 0.07)
    r.press("enter", 0.5)
    _snap(r, "cont")
    r.marker("multiline second")
    r.type_ascii("bar\"", 0.07)
    r.press("enter", 0.9)
    _snap(r, "out")
    r.marker("up")
    r.press("up", 0.5)
    _snap(r, "up")
    r.marker("ctrl-c")
    r.press("ctrl-c", 0.4)
    _snap(r, "cancelled")
    r.marker("ctrl-r")
    r.press("ctrl-r", 0.7)
    _snap(r, "search")
    r.marker("search type")
    r.type_ascii("foo", 0.1)
    r.pump(0.3)
    _snap(r, "search_foo")
    r.marker("search esc")
    r.press("esc", 0.4)
    _snap(r, "search_esc")
    r.marker("continuation ctrl-c")
    r.type_ascii("echo \"x", 0.07)
    r.press("enter", 0.5)
    _snap(r, "cont2")
    r.press("ctrl-c", 0.5)
    _snap(r, "cont2_cancel")


def check_fish_multiline_history(r):
    s = r.snaps
    out = []
    out.append(("fish multiline continuation row", len(s["cont"]["text"].split("\n")) >= 2 and "echo \"foo" in _line0(r, "cont"), repr(s["cont"]["text"].split("\n")[:4])))
    out.append(("fish multiline output", "foo" in s["out"]["text"] and "bar" in s["out"]["text"], repr(s["out"]["text"].split("\n")[:6])))
    out.append(("fish multiline recall", "echo \"foo" in s["up"]["text"] and "bar\"" in s["up"]["text"], repr(s["up"]["text"].split("\n")[:6])))
    out.append(("fish ctrl-r search UI", "search:" in s["search"]["text"], repr(s["search"]["text"].split("\n")[-4:])))
    out.append(("fish ctrl-c cancels continuation", _cursor_line(r, "cont2_cancel").strip().endswith(">") and 'echo "x' not in s["cont2_cancel"]["text"], repr(s["cont2_cancel"]["text"].split("\n")[-4:])))
    return out


def run_fish_wide(r):
    _run_wide(r, "ctrl-left")


def check_fish_wide(r):
    # prompt "user.tester.name@debian /... > " is 40 chars in the private session; derive from prefix snapshot
    s = r.snaps
    prompt_len = s["prefix"]["caret"] - 5
    out = check_wide(r, prompt_len, False, comb_extra=0)
    # fish's VTE GetText omits a combining mark attached to a base cell (observed quirk)
    line = _line0(r, "combining")
    out.append(("fish combining attached omitted by VTE", "é" not in line, repr(line)))
    return out


SCENARIOS = {
    "bash-wide": {
        "shell": "bash", "spec": {"ps1": "$ "},
        "run": run_bash_wide, "check": check_bash_wide,
    },
    "zsh-default-prompt": {
        "shell": "zsh", "spec": {"zshrc": ""},
        "run": run_zsh_default_prompt, "check": check_zsh_default_prompt,
    },
    "zsh-prompt-right": {
        "shell": "zsh", "spec": {"zshrc": ZSH_COLOR_RPROMPT},
        "run": run_zsh_prompt_right, "check": check_zsh_prompt_right,
    },
    "zsh-ohmy-prompt": {
        "shell": "zsh", "spec": {"zshrc": ZSH_OHMY},
        "run": run_zsh_ohmy, "check": check_zsh_ohmy,
    },
    "zsh-line-edit": {
        "shell": "zsh", "spec": {"zshrc": ZSH_PLAIN},
        "run": run_zsh_line_edit, "check": check_zsh_line_edit,
    },
    "zsh-completion": {
        "shell": "zsh", "spec": {"zshrc": ZSH_MENU},
        "run": run_zsh_completion, "check": check_zsh_completion,
    },
    "zsh-history-multiline": {
        "shell": "zsh", "spec": {"zshrc": ZSH_PLAIN},
        "run": run_zsh_history_multiline, "check": check_zsh_history_multiline,
    },
    "zsh-wide": {
        "shell": "zsh", "spec": {"zshrc": ZSH_COMB},
        "run": run_zsh_wide, "check": check_zsh_wide,
    },
    "zsh-wide-default-combining": {
        "shell": "zsh", "spec": {"zshrc": ZSH_PLAIN},
        "run": run_zsh_wide_default_combining, "check": check_zsh_wide_default_combining,
    },
    "zsh-wide-output": {
        "shell": "zsh", "spec": {"zshrc": ZSH_PLAIN},
        "run": run_zsh_wide_output, "check": check_zsh_wide_output,
    },
    "fish-autosuggestion": {
        "shell": "fish", "spec": {},
        "run": run_fish_autosuggestion, "check": check_fish_autosuggestion,
    },
    "fish-completion": {
        "shell": "fish", "spec": {"fish_init": FISH_NO_AUTO},
        "run": run_fish_completion, "check": check_fish_completion,
    },
    "fish-prompt-right": {
        "shell": "fish", "spec": {"fish_init": FISH_RPROMPT},
        "run": run_fish_prompt_right, "check": check_fish_prompt_right,
    },
    "fish-multiline-history": {
        "shell": "fish", "spec": {"fish_init": FISH_NO_AUTO},
        "run": run_fish_multiline_history, "check": check_fish_multiline_history,
    },
    "fish-wide": {
        "shell": "fish", "spec": {"fish_init": FISH_NO_AUTO},
        "run": run_fish_wide, "check": check_fish_wide,
    },
}
