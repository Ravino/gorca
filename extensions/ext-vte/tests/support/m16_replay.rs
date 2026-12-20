// SPDX-License-Identifier: GPL-3.0-or-later
//! Replay of M16 real-VTE recordings (zsh, fish, bash, wide characters) through the terminal
//! policy. The recordings are written by `tests/term/m16_probe.py` in a private headless session
//! with a real gnome-terminal-server (VTE 0.80); see `tests/term/README.md`.
//!
//! The driver rebuilds the screen from the recorded `text-changed` events, checks every recorded
//! `GetText` snapshot against the rebuilt screen and caret (so the recording is known to be
//! faithful), feeds the extension the keys and edits the host would, answers its screen reads,
//! and records what it says between markers. Both deliveries are supported: raw events, and the
//! ingress T-1 collapse (a delete followed at once by an insert becomes one `Replaced`).

#![allow(
    clippy::if_not_else,
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::match_same_arms
)]

use std::fmt::Write as _;

use gorca_ext_api::terminal::{
    Ms, RawKey, TermAction, TermConfig, TermEdit, TermInput, TermSnapshot, TerminalHooks, Unit,
    Urgency,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub at: Ms,
    pub text: String,
    pub unit: Unit,
    pub urgency: Urgency,
}

pub struct Replay {
    pub ext: Box<dyn TerminalHooks>,
    now: Ms,
    screen: Vec<char>,
    caret: u32,
    tick_due: Option<Ms>,
    read_due: Option<Ms>,
    pub said: Vec<Said>,
    pub actions: Vec<(Ms, TermAction)>,
    pub snaps: Vec<Option<TermSnapshot>>,
    /// Marker name and the index into `said` where it started.
    pub marks: Vec<(String, usize)>,
    /// Snapshots compared (for the faithfulness check).
    pub checked_snapshots: usize,
}

fn unicode_keysym(cp: u32) -> u32 {
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 | cp
    }
}

fn raw_key_of_name(name: &str) -> RawKey {
    let base = RawKey {
        keysym: 0,
        unichar: 0,
        phys: 0,
        shift: false,
        ctrl: false,
        alt: false,
        logo: false,
    };
    let mut k = base;
    let ks = |k: &mut RawKey, sym: u32| k.keysym = sym;
    match name {
        "backspace" => ks(&mut k, 0xff08),
        "tab" => ks(&mut k, 0xff09),
        "enter" => ks(&mut k, 0xff0d),
        "left" => ks(&mut k, 0xff51),
        "right" => ks(&mut k, 0xff53),
        "up" => ks(&mut k, 0xff52),
        "down" => ks(&mut k, 0xff54),
        "home" => ks(&mut k, 0xff50),
        "end" => ks(&mut k, 0xff57),
        "delete" => ks(&mut k, 0xffff),
        "insert" => ks(&mut k, 0xff63),
        "esc" | "escape" => ks(&mut k, 0xff1b),
        "pageup" => ks(&mut k, 0xff55),
        "pagedown" => ks(&mut k, 0xff56),
        "shift-tab" => {
            ks(&mut k, 0xff09);
            k.shift = true;
        }
        "ctrl-c" => {
            k.phys = b'c';
            k.ctrl = true;
            k.keysym = u32::from(b'c');
            k.unichar = 3;
        }
        "ctrl-a" => {
            k.phys = b'a';
            k.ctrl = true;
            k.keysym = u32::from(b'a');
        }
        "ctrl-b" => {
            k.phys = b'b';
            k.ctrl = true;
            k.keysym = u32::from(b'b');
        }
        "ctrl-d" => {
            k.phys = b'd';
            k.ctrl = true;
            k.keysym = u32::from(b'd');
        }
        "ctrl-e" => {
            k.phys = b'e';
            k.ctrl = true;
            k.keysym = u32::from(b'e');
        }
        "ctrl-f" => {
            k.phys = b'f';
            k.ctrl = true;
            k.keysym = u32::from(b'f');
        }
        "ctrl-k" => {
            k.phys = b'k';
            k.ctrl = true;
            k.keysym = u32::from(b'k');
        }
        "ctrl-l" => {
            k.phys = b'l';
            k.ctrl = true;
            k.keysym = u32::from(b'l');
        }
        "ctrl-n" => {
            k.phys = b'n';
            k.ctrl = true;
            k.keysym = u32::from(b'n');
        }
        "ctrl-p" => {
            k.phys = b'p';
            k.ctrl = true;
            k.keysym = u32::from(b'p');
        }
        "ctrl-r" => {
            k.phys = b'r';
            k.ctrl = true;
            k.keysym = u32::from(b'r');
        }
        "ctrl-u" => {
            k.phys = b'u';
            k.ctrl = true;
            k.keysym = u32::from(b'u');
        }
        "ctrl-w" => {
            k.phys = b'w';
            k.ctrl = true;
            k.keysym = u32::from(b'w');
        }
        "ctrl-z" => {
            k.phys = b'z';
            k.ctrl = true;
            k.keysym = u32::from(b'z');
        }
        "ctrl-left" => {
            ks(&mut k, 0xff51);
            k.ctrl = true;
        }
        "ctrl-right" => {
            ks(&mut k, 0xff53);
            k.ctrl = true;
        }
        "alt-b" => {
            k.phys = b'b';
            k.alt = true;
            k.keysym = u32::from(b'b');
        }
        "alt-f" => {
            k.phys = b'f';
            k.alt = true;
            k.keysym = u32::from(b'f');
        }
        "alt-d" => {
            k.phys = b'd';
            k.alt = true;
            k.keysym = u32::from(b'd');
        }
        "alt-left" => {
            ks(&mut k, 0xff51);
            k.alt = true;
        }
        "alt-right" => {
            ks(&mut k, 0xff53);
            k.alt = true;
        }
        "shift-left" => {
            ks(&mut k, 0xff51);
            k.shift = true;
        }
        "shift-right" => {
            ks(&mut k, 0xff53);
            k.shift = true;
        }
        "|" => {
            k.shift = true;
            k.keysym = u32::from(b'|');
            k.unichar = u32::from(b'|');
        }
        c if c.chars().count() == 1 => {
            let ch = c.chars().next().unwrap_or(' ');
            k.keysym = unicode_keysym(ch as u32);
            k.unichar = ch as u32;
            if ch.is_ascii_alphabetic() {
                k.phys = ch.to_ascii_lowercase() as u8;
            }
        }
        other => panic!("unknown key {other}"),
    }
    k
}

fn raw_key_of_event(e: &serde_json::Value) -> RawKey {
    match e["kind"].as_str().unwrap_or("") {
        "text" | "unicode-key" => {
            let ch = e["text"]
                .as_str()
                .unwrap_or(" ")
                .chars()
                .next()
                .unwrap_or(' ');
            RawKey {
                keysym: unicode_keysym(ch as u32),
                unichar: ch as u32,
                phys: if ch.is_ascii_alphabetic() {
                    ch.to_ascii_lowercase() as u8
                } else {
                    0
                },
                shift: false,
                ctrl: false,
                alt: false,
                logo: false,
            }
        }
        "keysym" => {
            let ks = u32::try_from(e["keysym"].as_u64().unwrap_or(0)).unwrap_or(0);
            let cp = if ks & 0xff00_0000 == 0x0100_0000 {
                ks & 0x00ff_ffff
            } else {
                ks
            };
            let ok = char::from_u32(cp).filter(|c| !c.is_control());
            RawKey {
                keysym: ks,
                unichar: ok.map_or(0, |c| c as u32),
                phys: 0,
                shift: false,
                ctrl: false,
                alt: false,
                logo: false,
            }
        }
        _ => raw_key_of_name(e["name"].as_str().unwrap_or("")),
    }
}

impl Replay {
    fn new(cfg: &TermConfig) -> Self {
        Self {
            ext: Box::new(ext_vte::VteExtension::new(cfg)),
            now: 0,
            screen: Vec::new(),
            caret: 0,
            tick_due: None,
            read_due: None,
            said: Vec::new(),
            actions: Vec::new(),
            snaps: Vec::new(),
            marks: Vec::new(),
            checked_snapshots: 0,
        }
    }

    fn deliver(&mut self, input: TermInput) {
        let mut out = Vec::new();
        self.ext.step(self.now, input, &mut out);
        self.snaps.push(self.ext.snapshot());
        for a in out {
            self.actions.push((self.now, a.clone()));
            match a {
                TermAction::Say {
                    text,
                    unit,
                    urgency,
                    sensitive: _,
                } => self.said.push(Said {
                    at: self.now,
                    text: ext_vte::english(&text),
                    unit,
                    urgency,
                }),
                TermAction::FetchScreen => self.read_due = Some(self.now + 2),
                TermAction::ArmTimer(t) => {
                    self.tick_due = Some(self.tick_due.map_or(t, |d| d.min(t)));
                }
                TermAction::ClaimKey | TermAction::Cue => {}
            }
        }
    }

    fn text(&self) -> String {
        self.screen.iter().collect()
    }

    fn advance_to(&mut self, t: Ms) {
        while self.now < t {
            self.now += 1;
            let mut guard = 0;
            while self.read_due.is_some_and(|d| d <= self.now) && guard < 8 {
                guard += 1;
                self.read_due = None;
                let input = TermInput::Screen {
                    text: self.text(),
                    caret: Some(self.caret),
                };
                self.deliver(input);
            }
            if self.tick_due.is_some_and(|d| d <= self.now) {
                self.tick_due = None;
                self.deliver(TermInput::Tick);
            }
        }
    }

    fn apply_insert(&mut self, off: usize, text: &str) {
        let at = off.min(self.screen.len());
        for (i, c) in text.chars().enumerate() {
            self.screen.insert(at + i, c);
        }
    }

    fn apply_delete(&mut self, off: usize, len: usize) {
        let end = (off + len).min(self.screen.len());
        let start = off.min(end);
        self.screen.drain(start..end);
    }
}

pub fn run(session: &str, collapse: bool) -> Replay {
    run_with(session, collapse, &TermConfig::default())
}

pub fn run_with(session: &str, collapse: bool, cfg: &TermConfig) -> Replay {
    let mut r = Replay::new(cfg);
    let mut pending_delete: Option<(u32, u32, Ms)> = None;
    let mut started = false;
    for line in session.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let e: serde_json::Value = serde_json::from_str(line).expect("fixture line");
        let t = e["t"].as_f64().unwrap_or(0.0) as Ms;
        r.advance_to(t);
        if let Some((off, len, at)) = pending_delete {
            let next_is_insert = e["ev"] == "text-changed" && e["kind"] == "insert";
            if !(collapse && next_is_insert && t.saturating_sub(at) <= 3) {
                if collapse {
                    r.deliver(TermInput::Edit(TermEdit::Delete { offset: off, len }));
                }
                pending_delete = None;
            }
        }
        match e["ev"].as_str().unwrap_or("") {
            "snapshot" => {
                let text = e["text"].as_str().unwrap_or("");
                if !started {
                    r.screen = text.chars().collect();
                    r.caret = u32::try_from(e["caret"].as_u64().unwrap_or(0)).unwrap_or(0);
                    r.deliver(TermInput::Focus);
                    started = true;
                } else {
                    r.advance_to(t + 100);
                    let got = r.text();
                    assert_eq!(
                        got, text,
                        "snapshot {:?} at {t} ms: rebuilt screen differs\nrebuilt: {got:?}\nrecorded: {text:?}",
                        e["name"]
                    );
                    assert_eq!(
                        u64::from(r.caret),
                        e["caret"].as_u64().unwrap_or(0),
                        "snapshot {:?} at {t} ms: caret differs",
                        e["name"]
                    );
                    r.checked_snapshots += 1;
                }
            }
            "marker" => r
                .marks
                .push((e["name"].as_str().unwrap_or("").to_owned(), r.said.len())),
            "key" => {
                let k = raw_key_of_event(&e);
                r.deliver(TermInput::Raw(k));
            }
            "caret" => {
                r.caret = u32::try_from(e["off"].as_u64().unwrap_or(0)).unwrap_or(0);
                r.deliver(TermInput::Caret(r.caret));
            }
            "text-changed" => {
                let off = e["off"].as_u64().unwrap_or(0) as usize;
                let len = e["len"].as_u64().unwrap_or(0) as usize;
                let text = e["text"].as_str().unwrap_or("").to_owned();
                if e["kind"] == "insert" {
                    r.apply_insert(off, &text);
                    let edit = if collapse && pending_delete.take().is_some() {
                        TermEdit::Replaced
                    } else {
                        TermEdit::Insert {
                            offset: off as u32,
                            len: len as u32,
                            text: Some(text),
                        }
                    };
                    r.deliver(TermInput::Edit(edit));
                } else {
                    // A delete carries the deleted text; a payload cut at the probe's cap is
                    // allowed to be shorter (only long floods cut, never the corpus).
                    let n = text.chars().count();
                    assert!(
                        n == len || e["text_chars"].as_u64() == Some(len as u64),
                        "delete payload {n} != len {len} at {t} ms"
                    );
                    r.apply_delete(off, len);
                    if collapse {
                        pending_delete = Some((off as u32, len as u32, t));
                    } else {
                        r.deliver(TermInput::Edit(TermEdit::Delete {
                            offset: off as u32,
                            len: len as u32,
                        }));
                    }
                }
            }
            _ => {}
        }
    }
    r.advance_to(r.now + 2000);
    r
}

/// What was said between the marker `name` and the next one.
pub fn during<'a>(r: &'a Replay, name: &str) -> Vec<&'a Said> {
    let i = r
        .marks
        .iter()
        .position(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no marker {name}"));
    let from = r.marks[i].1;
    let to = r.marks.get(i + 1).map_or(r.said.len(), |(_, s)| *s);
    r.said[from..to].iter().collect()
}

pub fn texts(v: &[&Said]) -> Vec<String> {
    v.iter().map(|s| s.text.clone()).collect()
}

/// Print a readable transcript of one fixture (diagnostics: `M16_FIXTURE=path cargo test ... -- --nocapture`).
pub fn transcript(r: &Replay) -> String {
    let mut s = String::new();
    for (i, (name, at)) in r.marks.iter().enumerate() {
        let to = r.marks.get(i + 1).map_or(r.said.len(), |(_, n)| *n);
        let said: Vec<String> = r.said[*at..to].iter().map(|x| x.text.clone()).collect();
        let _ = writeln!(s, "{name}: {said:?}");
    }
    s
}
