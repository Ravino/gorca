// SPDX-License-Identifier: GPL-3.0-or-later
//! M16 terminal corpus: zsh, fish, wide characters and terminal edge cases replayed from real
//! VTE recordings (`tests/term/m16_probe.py`) through the terminal policy.
//!
//! The fixtures live in `tests/fixtures/m16/`; the scenarios that produce them are in
//! `tests/term/m16_scenarios.py`. Each test runs both deliveries (raw events and the ingress
//! T-1 collapse), checks that the replay is faithful (every recorded `GetText` snapshot matches
//! the screen rebuilt from the events and the caret) and then asserts what a user should hear.
//! The gap tests found by the M16 corpus assert the fixed behaviour alongside the flow tests.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used, dead_code)]

#[path = "support/m16_replay.rs"]
mod driver;

use driver::{Replay, during, run, run_with, texts, transcript};
use gorca_ext_api::terminal::TermConfig;

const NAMES: [&str; 15] = [
    "bash-wide",
    "zsh-default-prompt",
    "zsh-prompt-right",
    "zsh-ohmy-prompt",
    "zsh-line-edit",
    "zsh-completion",
    "zsh-history-multiline",
    "zsh-wide",
    "zsh-wide-default-combining",
    "zsh-wide-output",
    "fish-autosuggestion",
    "fish-completion",
    "fish-prompt-right",
    "fish-multiline-history",
    "fish-wide",
];

fn fixture(name: &str) -> &'static str {
    match name {
        "bash-wide" => include_str!("fixtures/m16/bash-wide.jsonl"),
        "zsh-default-prompt" => include_str!("fixtures/m16/zsh-default-prompt.jsonl"),
        "zsh-prompt-right" => include_str!("fixtures/m16/zsh-prompt-right.jsonl"),
        "zsh-ohmy-prompt" => include_str!("fixtures/m16/zsh-ohmy-prompt.jsonl"),
        "zsh-line-edit" => include_str!("fixtures/m16/zsh-line-edit.jsonl"),
        "zsh-completion" => include_str!("fixtures/m16/zsh-completion.jsonl"),
        "zsh-history-multiline" => include_str!("fixtures/m16/zsh-history-multiline.jsonl"),
        "zsh-wide" => include_str!("fixtures/m16/zsh-wide.jsonl"),
        "zsh-wide-default-combining" => {
            include_str!("fixtures/m16/zsh-wide-default-combining.jsonl")
        }
        "zsh-wide-output" => include_str!("fixtures/m16/zsh-wide-output.jsonl"),
        "fish-autosuggestion" => include_str!("fixtures/m16/fish-autosuggestion.jsonl"),
        "fish-completion" => include_str!("fixtures/m16/fish-completion.jsonl"),
        "fish-prompt-right" => include_str!("fixtures/m16/fish-prompt-right.jsonl"),
        "fish-multiline-history" => include_str!("fixtures/m16/fish-multiline-history.jsonl"),
        "fish-wide" => include_str!("fixtures/m16/fish-wide.jsonl"),
        other => panic!("unknown fixture {other}"),
    }
}

fn heard(r: &Replay, marker: &str) -> Vec<String> {
    texts(&during(r, marker))
}

fn expect(r: &Replay, marker: &str, want: &[&str]) {
    let want: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(heard(r, marker), want, "marker {marker:?}");
}

/// Run the scenario through both deliveries (raw and T-1 collapse).
fn each(name: &str, check: impl Fn(&Replay)) {
    for collapse in [false, true] {
        let r = run(fixture(name), collapse);
        let label = if collapse { "collapsed" } else { "raw" };
        eprintln!("--- {name} ({label})");
        check(&r);
    }
}

fn each_with(name: &str, cfg: &TermConfig, check: impl Fn(&Replay)) {
    for collapse in [false, true] {
        let r = run_with(fixture(name), collapse, cfg);
        check(&r);
    }
}

/// Every recording must be internally consistent (rebuilt screen and caret equal every recorded
/// `GetText` snapshot) and the policy must behave the same whether the host delivers raw edits or
/// the T-1 collapsed edit.
#[test]
fn every_fixture_is_faithful_and_delivery_independent() {
    for name in NAMES {
        let raw = run(fixture(name), false);
        let col = run(fixture(name), true);
        assert!(
            raw.checked_snapshots >= 2,
            "{name}: check the fixtures were recorded with snapshots"
        );
        assert_eq!(
            raw.checked_snapshots, col.checked_snapshots,
            "{name}: snapshot count"
        );
        assert_eq!(
            transcript(&raw),
            transcript(&col),
            "{name}: raw and T-1 collapsed transcripts differ"
        );
    }
}

// ---- bash and wide characters -----------------------------------------------------------------

#[test]
fn bash_wide_typing_motions_and_command_echo() {
    each("bash-wide", |r| {
        expect(r, "start", &[]);
        expect(r, "type echo", &["e", "c", "h", "o", " "]);
        expect(r, "type cjk", &["日", "本"]);
        expect(r, "type emoji", &["😀"]);
        expect(r, "type combining", &["e", "\u{301}"]);
        expect(r, "type rtl", &["م", "ر", "ح", "ب", "ا"]);
        expect(r, "left over rtl", &["ا"]);
        expect(r, "left over emoji", &["ب", "ح", "ر", "م", "e"]);
        expect(r, "home end", &["e", "blank"]);
        expect(r, "backspace delete", &["ا"]);
        expect(r, "enter", &["日本😀e\u{301}مرحب\n$"]);
    });
}

#[test]
fn zsh_wide_typing_motions_and_command_echo() {
    each("zsh-wide", |r| {
        expect(r, "start", &[]);
        expect(r, "type echo", &["e", "c", "h", "o", " "]);
        expect(r, "type cjk", &["日", "本"]);
        expect(r, "type emoji", &["😀"]);
        expect(r, "type combining", &["e", "\u{301}"]);
        expect(r, "type rtl", &["م", "ر", "ح", "ب", "ا"]);
        expect(r, "left", &["ا"]);
        expect(r, "left2", &["ب"]);
        expect(r, "left through emoji", &["ح", "ر", "م", "e", "😀"]);
        expect(r, "right", &["e"]);
        // zsh's Alt+B stops after the CJK run (col 11): the screen run `日本` is read as one chunk.
        expect(r, "word-left", &["日本"]);
        expect(r, "end", &["blank"]);
        expect(r, "backspace", &["ا"]);
        expect(r, "delete", &[" "]);
        expect(r, "enter", &["日本😀e\u{301}مرحب\nu@h %"]);
    });
}

#[test]
fn fish_wide_typing_motions_and_command_echo() {
    each("fish-wide", |r| {
        expect(r, "start", &[]);
        expect(r, "type echo", &["e", "c", "h", "o", " "]);
        expect(r, "type cjk", &["日", "本"]);
        expect(r, "type emoji", &["😀"]);
        expect(r, "type combining", &["e", "\u{301}"]);
        expect(r, "type rtl", &["م", "ر", "ح", "ب", "ا"]);
        expect(r, "left", &["ا"]);
        expect(r, "left2", &["ب"]);
        expect(r, "left through emoji", &["ح", "ر", "م", "e"]);
        expect(r, "right", &["م"]);
        expect(r, "word-left", &["eمرحبا"]);
        expect(r, "end", &["blank"]);
        expect(r, "backspace", &["ا"]);
        expect(r, "delete", &[]);
        expect(
            r,
            "enter",
            &["日本😀e\u{301}مرحب\nuser.tester.name@debian /t/m/fish-wide>"],
        );
    });
}

#[test]
fn wide_output_keeps_combining_cjk_emoji_flags_zwj_and_rtl_verbatim() {
    let line = "e\u{301} 日本 😀 🇳🇱 👨\u{200d}👩\u{200d}👧 مرحبا";
    each("zsh-wide-output", |r| {
        let said = heard(r, "printf wide");
        let out = said
            .iter()
            .find(|s| s.starts_with("e\u{301} 日本"))
            .unwrap_or_else(|| panic!("wide output line not spoken: {said:?}"));
        assert!(
            out.starts_with(&format!("{line}\n")),
            "wide output line altered: {out:?}"
        );
        // The output is one utterance of the whole line; it is not split at combining marks,
        // emoji modifiers, ZWJ sequences, flags or RTL runs.
        assert_eq!(said.iter().filter(|s| s.contains("日本")).count(), 1);
    });
}

#[test]
fn zsh_without_combining_chars_does_not_read_a_placeholder() {
    each("zsh-wide-default-combining", |r| {
        expect(r, "type combining", &["e", "\u{301}"]);
        // Crossing the cluster should read the cluster base, not a character of `<0301>`.
        expect(r, "left", &["e"]);
    });
}

// ---- zsh -------------------------------------------------------------------------------------

/// A synthetic recording of a prompt with prior history, with extra rows below the prompt.
/// Up recovers `echo two`, Up again `echo one`, Down `echo two`; the rows below stay on screen.
fn history_with_rows_below(below: &[&str]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut event = |v: serde_json::Value| out.push(v.to_string());
    let screen = |cmd: &str| {
        let mut rows = vec![
            "u@h % echo two".to_owned(),
            "two".to_owned(),
            if cmd.is_empty() {
                "u@h % ".to_owned()
            } else {
                format!("u@h % {cmd}")
            },
        ];
        rows.extend(below.iter().map(|s| (*s).to_owned()));
        rows.join("\n")
    };
    let start = "u@h % echo two\ntwo\nu@h % ".chars().count();
    let prompt_end = start;
    let after = start + 8;
    event(serde_json::json!({
        "ev": "snapshot", "name": "idle", "text": screen(""), "caret": prompt_end, "t": 100
    }));
    event(serde_json::json!({"ev": "marker", "name": "start", "t": 1000}));
    // Up 1: the prompt line gains "echo two".
    event(serde_json::json!({"ev": "marker", "name": "up1", "t": 1001}));
    event(serde_json::json!({"ev": "key", "name": "up", "t": 1002}));
    event(serde_json::json!({
        "ev": "text-changed", "kind": "insert", "off": prompt_end, "len": 8,
        "text": "echo two", "text_chars": 8, "t": 1010
    }));
    event(serde_json::json!({"ev": "caret", "off": after, "t": 1011}));
    event(serde_json::json!({
        "ev": "snapshot", "name": "up1", "text": screen("echo two"), "caret": after, "t": 1500
    }));
    // Up 2: "echo two" becomes "echo one".
    event(serde_json::json!({"ev": "marker", "name": "up2", "t": 1501}));
    event(serde_json::json!({"ev": "key", "name": "up", "t": 1502}));
    event(serde_json::json!({
        "ev": "text-changed", "kind": "delete", "off": prompt_end, "len": 8,
        "text": "echo two", "text_chars": 8, "t": 1510
    }));
    event(serde_json::json!({
        "ev": "text-changed", "kind": "insert", "off": prompt_end, "len": 8,
        "text": "echo one", "text_chars": 8, "t": 1510
    }));
    event(serde_json::json!({"ev": "caret", "off": after, "t": 1511}));
    event(serde_json::json!({
        "ev": "snapshot", "name": "up2", "text": screen("echo one"), "caret": after, "t": 2000
    }));
    // Down: back to "echo two".
    event(serde_json::json!({"ev": "marker", "name": "down", "t": 2001}));
    event(serde_json::json!({"ev": "key", "name": "down", "t": 2002}));
    event(serde_json::json!({
        "ev": "text-changed", "kind": "delete", "off": prompt_end, "len": 8,
        "text": "echo one", "text_chars": 8, "t": 2010
    }));
    event(serde_json::json!({
        "ev": "text-changed", "kind": "insert", "off": prompt_end, "len": 8,
        "text": "echo two", "text_chars": 8, "t": 2010
    }));
    event(serde_json::json!({"ev": "caret", "off": after, "t": 2011}));
    event(serde_json::json!({
        "ev": "snapshot", "name": "down", "text": screen("echo two"), "caret": after, "t": 2500
    }));
    event(serde_json::json!({"ev": "marker", "name": "end", "t": 2501}));
    out.join("\n")
}

#[test]
fn history_recall_works_with_a_status_row_or_output_below_the_prompt() {
    for below in [
        &["[0] 0:bash*"][..],
        &["build: 42%", "background: done"][..],
    ] {
        let fixture = history_with_rows_below(below);
        for collapse in [false, true] {
            let r = run(&fixture, collapse);
            expect(&r, "up1", &["echo two"]);
            expect(&r, "up2", &["echo one"]);
            expect(&r, "down", &["echo two"]);
        }
    }
}

#[test]
fn zsh_default_prompt_history_and_blank() {
    each("zsh-default-prompt", |r| {
        expect(r, "start", &[]);
        expect(r, "type", &["e", "c", "h", "o", " ", "h", "i"]);
        expect(r, "enter", &["hi\ndebian%"]);
        expect(r, "up", &["echo hi"]);
        expect(r, "down", &["blank"]);
    });
}

#[test]
fn zsh_colored_prompt_with_right_prompt_does_not_leak_into_recall() {
    each("zsh-prompt-right", |r| {
        expect(r, "start", &[]);
        expect(r, "type", &["e", "c", "h", "o", " ", "h", "i"]);
        // The right prompt is padded to the right edge on the same screen row; the prompt line
        // still ends before the command and the right prompt is not spoken with it.
        let enter = heard(r, "enter");
        assert!(
            enter.iter().any(|s| s.starts_with("hi\n")),
            "output and prompt line: {enter:?}"
        );
        assert!(
            enter.iter().all(|s| !s.contains("[12:34]")),
            "the right prompt must not be spoken with the prompt line: {enter:?}"
        );
        // Recall must contain the command only, not the padded right prompt text.
        expect(r, "up", &["echo hi"]);
        expect(r, "edit x", &["x"]);
        expect(r, "backspace", &["x"]);
        // Ctrl+U with zle leaves trailing blanks on the row; echo of the edit is per key.
        let trailing = heard(r, "trailing space");
        assert_eq!(trailing.first().map(String::as_str), Some("echo hi"));
        assert!(
            trailing.iter().all(|s| s.len() <= 1 || s == "echo hi"),
            "no right-prompt chunks in line editing: {trailing:?}"
        );
    });
}

#[test]
fn zsh_ohmy_prompt_typing_and_enter() {
    each("zsh-ohmy-prompt", |r| {
        expect(r, "type", &["e", "c", "h", "o", " ", "h", "i"]);
        let enter = heard(r, "enter");
        assert!(enter.iter().any(|s| s.starts_with("hi\n")), "{enter:?}");
        assert!(enter.iter().any(|s| s.ends_with("➜")), "{enter:?}");
        expect(r, "edit", &["x"]);
        expect(r, "backspace", &["x"]);
    });
}

#[test]
fn zsh_ohmy_prompt_history_recall_works_with_prompt_regex() {
    let cfg = TermConfig {
        // Matches both the bare prompt (`zsh-ohmy-pro ➜`) and a prompt with a command. A bare
        // marker in `prompt_markers` would also work (the bare-prompt fallback trims the space).
        prompt_regex: r"^.*?➜(?: |$)".to_owned(),
        ..TermConfig::default()
    };
    each_with("zsh-ohmy-prompt", &cfg, |r| {
        expect(r, "up", &["echo hi"]);
        expect(r, "edit", &["x"]);
        expect(r, "backspace", &["x"]);
    });
}

#[test]
fn zsh_ohmy_prompt_history_recall_excludes_prompt_by_default() {
    each("zsh-ohmy-prompt", |r| {
        expect(r, "up", &["echo hi"]);
    });
}

#[test]
fn zsh_line_editing_and_motions() {
    each("zsh-line-edit", |r| {
        expect(
            r,
            "type line",
            &[
                "a", "l", "p", "h", "a", " ", "b", "e", "t", "a", " ", "g", "a", "m", "m", "a",
            ],
        );
        expect(r, "home", &["a"]);
        expect(r, "end", &["blank"]);
        expect(r, "left", &["a"]);
        expect(r, "right", &["blank"]);
        expect(r, "ctrl-a", &["a"]);
        expect(r, "ctrl-e", &["blank"]);
        expect(r, "alt-b", &["gamma"]);
        expect(r, "alt-f", &["gamma"]);
        expect(r, "ctrl-left", &["gamma"]);
        expect(r, "ctrl-right", &["gamma"]);
        expect(r, "ctrl-w", &["gamma"]);
        expect(r, "ctrl-k", &[]);
        expect(r, "ctrl-u", &["alpha beta"]);
        expect(r, "tab complete", &["e", "c", "echo"]);
        expect(r, "backspace", &["o"]);
        expect(r, "enter", &["zsh: command not found: ech\nu@h %"]);
    });
}

#[test]
fn zsh_completion_menu_selection_flow() {
    each("zsh-completion", |r| {
        expect(
            r,
            "type",
            &[
                "l", "s", " ", "/", "u", "s", "r", "/", "b", "i", "n", "/", "b",
            ],
        );
        let list = heard(r, "tab list");
        assert_eq!(list.len(), 1, "one list utterance: {list:?}");
        for cand in ["b2sum*", "base32*", "base64*", "bzgrep*"] {
            assert!(list[0].contains(cand), "missing {cand} in {:?}", list[0]);
        }
        expect(r, "tab select", &["/usr/bin/b2sum"]);
        expect(r, "down", &["/usr/bin/base32"]);
        expect(r, "down2", &["/usr/bin/base64"]);
        expect(r, "enter accept", &[]);
        expect(r, "ctrl-c", &["u@h %"]);
    });
}

#[test]
fn zsh_menu_select_speaks_only_the_candidate() {
    each("zsh-completion", |r| {
        let down = heard(r, "down");
        assert!(down.iter().any(|s| s.contains("base32")), "{down:?}");
        assert!(
            down.iter().all(|s| !s.contains("ls /usr/bin/")),
            "menu selection should name the candidate, not re-read the command line: {down:?}"
        );
    });
}

#[test]
fn zsh_history_recall_reverse_search_and_multiline_editing() {
    each("zsh-history-multiline", |r| {
        expect(r, "type one", &["e", "c", "h", "o", " ", "o", "n", "e"]);
        expect(r, "enter one", &["one\nu@h %"]);
        expect(r, "type two", &["e", "c", "h", "o", " ", "t", "w", "o"]);
        expect(r, "enter two", &["two\nu@h %"]);
        expect(r, "up1", &["echo two"]);
        expect(r, "up2", &["echo one"]);
        expect(r, "down", &["echo two"]);
        expect(r, "ctrl-r", &["bck-i-search: _"]);
        // The typed query characters are echoed once; the redrawn search prompt is not re-read.
        expect(r, "search type", &["t", "w", "o"]);
        expect(
            r,
            "multiline quote",
            &["e", "c", "h", "o", " ", "\"", "f", "o", "o", "dquote>"],
        );
        expect(
            r,
            "multiline second",
            &["b", "a", "r", "\"", "foo\nbar\nu@h %"],
        );
        expect(r, "multiline esc", &["u@h %"]);
        expect(
            r,
            "multiline backslash",
            &["e", "c", "h", "o", " ", "a", " ", "\\", ">", "b"],
        );
        expect(r, "backslash ctrl-c", &["> b\nu@h %"]);
    });
}

#[test]
fn zsh_multiline_history_recall_keeps_lines_apart() {
    each("zsh-history-multiline", |r| {
        let up = heard(r, "multiline up");
        assert!(
            up.iter().any(|s| s.contains("foo") && s.contains("bar")),
            "recall must include both lines: {up:?}"
        );
        assert!(
            up.iter().all(|s| !s.contains("foobar")),
            "recalled rows were concatenated: {up:?}"
        );
    });
}

#[test]
fn zsh_reverse_search_accept_speaks_the_rerun_output() {
    each("zsh-history-multiline", |r| {
        let accepted = heard(r, "search enter");
        assert!(
            accepted.iter().any(|s| s.contains("two")),
            "accepting the search should speak the executed command or its output: {accepted:?}"
        );
    });
}

// ---- fish ------------------------------------------------------------------------------------

#[test]
fn fish_autosuggestion_completion_and_history() {
    each("fish-autosuggestion", |r| {
        expect(r, "start", &[]);
        // Ghost text after the caret is not user input; see the gap test below.
        expect(r, "type c", &["c"]);
        expect(r, "type ho", &["h", "o"]);
        let enter = heard(r, "enter");
        assert!(enter.iter().any(|s| s.starts_with("hi\n")), "{enter:?}");
        expect(r, "up", &["echo hi"]);
        expect(r, "down", &["blank"]);
    });
}

#[test]
fn fish_autosuggestion_is_not_spoken() {
    each("fish-autosuggestion", |r| {
        expect(r, "type e", &["e"]);
        expect(r, "space hi", &[" ", "h", "i"]);
    });
}

#[test]
fn fish_pager_completion_and_cancel() {
    each("fish-completion", |r| {
        expect(
            r,
            "type",
            &[
                "l", "s", " ", "/", "u", "s", "r", "/", "b", "i", "n", "/", "b",
            ],
        );
        let pager = heard(r, "tab pager");
        assert_eq!(pager.len(), 1, "one pager utterance: {pager:?}");
        for cand in ["…usr/bin/b2sum", "…usr/bin/base32", "…usr/bin/bzexe"] {
            assert!(pager[0].contains(cand), "missing {cand} in {:?}", pager[0]);
        }
        expect(r, "tab select", &["/usr/bin/b2sum"]);
        expect(r, "down", &["/usr/bin/base32"]);
        let esc = heard(r, "esc");
        assert!(esc.iter().any(|s| s.ends_with("ls /usr/bin/b")), "{esc:?}");
        let enter = heard(r, "enter");
        assert!(
            enter
                .iter()
                .any(|s| s.starts_with("ls: cannot access '/usr/bin/b'")),
            "{enter:?}"
        );
    });
}

#[test]
fn fish_pager_speaks_only_the_candidate() {
    each("fish-completion", |r| {
        let down = heard(r, "down");
        assert!(down.iter().any(|s| s.contains("base32")), "{down:?}");
        assert!(
            down.iter().all(|s| !s.contains("ls /usr/bin/")),
            "pager selection should name the candidate, not re-read the command line: {down:?}"
        );
    });
}

#[test]
fn fish_right_prompt_does_not_leak_into_recall() {
    each("fish-prompt-right", |r| {
        expect(r, "type", &["e", "c", "h", "o", " ", "h", "i"]);
        let enter = heard(r, "enter");
        assert!(enter.iter().any(|s| s.starts_with("hi\n")), "{enter:?}");
        assert!(enter.iter().all(|s| !s.contains("[R]")), "{enter:?}");
        expect(r, "up", &["echo hi"]);
    });
}

#[test]
fn fish_multiline_editing_search_and_continuation_cancel() {
    each("fish-multiline-history", |r| {
        expect(
            r,
            "multiline quote",
            &["e", "c", "h", "o", " ", "\"", "f", "o", "o"],
        );
        let second = heard(r, "multiline second");
        assert_eq!(&second[..4], ["b", "a", "r", "\""]);
        assert!(
            second.iter().any(|s| s.contains("foo\nbar\n")),
            "{second:?}"
        );
        expect(r, "ctrl-c", &["user.tester.name@debian /t/m/fish-multili>"]);
        let ctrl_r = heard(r, "ctrl-r");
        assert!(ctrl_r.iter().any(|s| s.contains("search:")), "{ctrl_r:?}");
        // Query characters are echoed once; the redrawn search UI and candidate rows are not read.
        expect(r, "search type", &["f", "o", "o"]);
        expect(
            r,
            "search esc",
            &["user.tester.name@debian /t/m/fish-multili>"],
        );
        let cont = heard(r, "continuation ctrl-c");
        assert_eq!(&cont[..7], ["e", "c", "h", "o", " ", "\"", "x"]);
    });
}

#[test]
fn fish_multiline_history_recall_does_not_keep_indent() {
    each("fish-multiline-history", |r| {
        let up = heard(r, "up");
        assert!(
            up.iter().all(|s| !s.contains("        ")),
            "recalled multiline command keeps prompt-width indentation: {up:?}"
        );
    });
}

// ---- diagnostics -----------------------------------------------------------------------------

fn dump(name: &str) {
    let raw = run(fixture(name), false);
    eprintln!(
        "=== {name} raw ({} snapshots checked)\n{}",
        raw.checked_snapshots,
        transcript(&raw)
    );
    let col = run(fixture(name), true);
    if transcript(&col) != transcript(&raw) {
        eprintln!("--- {name} collapsed\n{}", transcript(&col));
    }
}

#[test]
#[ignore = "diagnostic: M16_DUMP=1 cargo test -p ext-vte --test m16_replay -- --ignored --nocapture"]
fn dump_fixtures() {
    if std::env::var_os("M16_DUMP").is_none() {
        return;
    }
    for n in NAMES {
        dump(n);
    }
}
