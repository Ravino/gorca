// SPDX-License-Identifier: GPL-3.0-or-later
//! The identity strings of a third-party manifest: `name` and `author` (ADR-0031 MV-6).
//!
//! **Owner decision: a plugin's id, name and author are ASCII only.** They are what gorca speaks
//! and shows as *who* did something, so a plugin may not choose a string that looks or sounds
//! like the system in some other script. Allowed: letters `A-Z a-z`, digits, the space and
//! `. - _ ' ( ) &`. The *content* a plugin contributes (labels, names of page nodes, its message
//! catalogs) stays fully Unicode; only identity fields are restricted.
//!
//! The comparison with reserved words is then simple: ASCII case folding, separators and
//! punctuation dropped, and a small fold of the look-alikes that remain inside ASCII (`0` is `o`,
//! `1` is `l`, `rn` is `m`, `vv` is `w`).

/// Words and phrases no third party may be named, or use as a whole word of its name: the
/// system's own cues, system scopes, other screen readers (what gorca presents itself as, or is
/// mistaken for), and the common Russian cue words in Latin transliteration (a Russian voice reads
/// "Oshibka" as the word for "error"). Compared by [`spoof_key`], so spacing, case, punctuation and
/// the look-alike digits do not matter.
pub const RESERVED_NAMES: &[&str] = &[
    "gnome",
    "gnome shell",
    "shell",
    "authentication dialog",
    "system",
    "screen reader",
    "password",
    "passcode",
    "authentication",
    "authorization",
    "polkit",
    "keyring",
    "lock screen",
    "login",
    "log in",
    "sign in",
    "notice",
    "notification",
    "notifications",
    "alert",
    "security",
    "update",
    "error",
    "warning",
    "confirmation",
    "permission",
    "permissions",
    "administrator",
    "root",
    "sudo",
    "orca",
    "nvda",
    "voiceover",
    "jaws",
    "narrator",
    "speech dispatcher",
    // Russian cues, transliterated.
    "oshibka",
    "parol",
    "sistema",
    "vnimanie",
    "preduprezhdenie",
    "uvedomlenie",
    "uvedomleniya",
    "bezopasnost",
    "obnovlenie",
    "administrator",
    "razreshenie",
    "podtverzhdenie",
];

/// Words that are reserved only as the **whole** name or author (`Help`, `Settings`): a common word
/// that is fine inside a longer name (`Help Center`) but is the system's own when it stands alone.
pub const RESERVED_WHOLE: &[&str] = &["help", "settings", "preferences", "about", "support"];

/// The brand no name may start with and no author may be.
const BRAND: &str = "gorca";

/// True when every character of `s` is allowed in an identity string.
#[must_use]
pub fn ascii_identity(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '\'' | '(' | ')' | '&')
    })
}

/// The comparison key of an identity string: ASCII lower case, letters and digits only (spaces
/// and punctuation dropped), then the look-alike fold `0`->`o`, `3`->`e`, `4`->`a`, `5`->`s`,
/// `7`->`t`, `rn`->`m`, `vv`->`w`, and `1` -> `one` (`l` or `i`: both are read).
fn fold_key(s: &str, one: char) -> String {
    let base: String = s
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    base.replace("rn", "m")
        .replace("vv", "w")
        .replace('0', "o")
        .replace('1', &one.to_string())
        .replace('3', "e")
        .replace('4', "a")
        .replace('5', "s")
        .replace('7', "t")
}

/// [`fold_key`] reading `1` as `l`.
#[must_use]
pub fn spoof_key(s: &str) -> String {
    fold_key(s, 'l')
}

/// The spoken form of a [`spoof_key`], for the brand check of a name only: speech reads
/// "Gorka", "Gorqa" and "Gorcka" like "gorca", so `ck`, `k` and `q` fold to `c` and doubled
/// letters collapse. Applied after the visual fold.
#[must_use]
pub fn phonetic_key(s: &str) -> String {
    let folded = spoof_key(s)
        .replace("gh", "g")
        .replace("kh", "k")
        .replace("ck", "c")
        .replace(['k', 'q'], "c");
    let mut out = String::with_capacity(folded.len());
    for c in folded.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

/// True for a character that must never reach a terminal or a spoken review as itself: C0
/// controls (ESC, newline, tab...), DEL, C1 controls, bidi controls, zero-width and other format
/// characters, line and paragraph separators, variation selectors, tag characters and the other
/// default-ignorables. Std has no general-category table, so the ranges are listed.
#[must_use]
pub fn unsafe_display(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// True when `s` has no [`unsafe_display`] character.
#[must_use]
pub fn display_safe(s: &str) -> bool {
    !s.chars().any(unsafe_display)
}

/// `s` with every [`unsafe_display`] character (newline and tab included) replaced by a visible
/// escape such as `\u{1b}`: one line, safe to print. Every string a package supplies goes through
/// this before the command prints it.
#[must_use]
pub fn sanitize(s: &str) -> String {
    use std::fmt::Write as _;
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if unsafe_display(c) {
            let _ = write!(o, "\\u{{{:x}}}", u32::from(c));
        } else {
            o.push(c);
        }
    }
    o
}

/// Like [`sanitize`] but leaves `\n` alone (the command's own line breaks).
#[must_use]
pub fn sanitize_lines(s: &str) -> String {
    s.split('\n').map(sanitize).collect::<Vec<_>>().join("\n")
}

/// Which identity field is being judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// `name`: spoken as the add-on's attribution. Its key may not start with the brand.
    Name,
    /// `author`: shown in review. Only whole words count, so a real surname that merely begins
    /// with the letters of the brand passes.
    Author,
}

/// Split a word at `lower -> Upper` transitions (`GorcaSoft` is `Gorca` + `Soft`).
fn camel_segments(word: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev_lower = false;
    for (i, c) in word.char_indices() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push(&word[start..i]);
            start = i;
        }
        prev_lower = c.is_ascii_lowercase();
    }
    out.push(&word[start..]);
    out
}

/// True when a word of `text` spells the brand as a whole: separated by spaces or punctuation
/// (`Gorca Soft`, `gorca-soft`, `g.o.r.c.a`) or joined by CamelCase (`GorcaSoft`, `SoftGorca`).
/// A longer word that merely begins with the letters (`Gorcakova`) is not a hit.
fn author_word_hit(text: &str) -> bool {
    let brand = spoof_key(BRAND);
    text.split_whitespace().any(|token| {
        spoof_key(token) == brand
            || token
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| !w.is_empty())
                .flat_map(camel_segments)
                .any(|seg| spoof_key(seg) == brand)
    })
}

/// The words of `text`: split at every non-alphanumeric character, then at CamelCase joins. The one
/// segmenter of the reserved-name checks, so "GNOME-Shell", "Gnome_Shell", "GnomeShell" and
/// "System.Alert" are all two words.
fn word_segments(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .flat_map(camel_segments)
        .collect()
}

/// True when `text`, as a whole or as a run of its words (split at spaces, punctuation and
/// CamelCase), spells a reserved name. `System Alert`, `Password Manager` and `NotificationCenter`
/// are hits; `Systems Monitor` is not (a different word). `1` is read both as `l` and as `i`.
fn contains_reserved(text: &str) -> bool {
    let segments = word_segments(text);
    for one in ['l', 'i'] {
        let words: Vec<String> = segments.iter().map(|w| fold_key(w, one)).collect();
        let reserved: Vec<String> = RESERVED_NAMES.iter().map(|r| fold_key(r, one)).collect();
        for i in 0..words.len() {
            let mut joined = String::new();
            for w in &words[i..] {
                joined.push_str(w);
                if joined.len() > 40 {
                    break;
                }
                if reserved.contains(&joined) {
                    return true;
                }
            }
        }
    }
    false
}

/// Why `text` may not be used as `field`, or `None` when it may (ADR-0031 MV-6). `text` has
/// already passed [`ascii_identity`].
///
/// * The key of the whole text must not equal a reserved name or a whole-only word.
/// * A name, or an author of two or more words, must not contain a reserved name as a run of
///   words.
/// * `Name`: the key must not be empty and must not start with the brand.
/// * `Author`: the key of the whole text, and of each separate word, must not be the brand.
#[must_use]
pub fn attribution_conflict(field: Field, text: &str) -> Option<&'static str> {
    let key = spoof_key(text);
    if key.is_empty() {
        return Some("has no letters or digits");
    }
    // A name is checked as a run of words; so is an author of two or more words (a single word,
    // a surname, is only compared as a whole).
    let multi_word = word_segments(text).len() >= 2;
    if (field == Field::Name || multi_word) && contains_reserved(text) {
        return Some("is, or contains, a name reserved for the system");
    }
    if ['l', 'i'].iter().any(|one| {
        let k = fold_key(text, *one);
        RESERVED_NAMES
            .iter()
            .chain(RESERVED_WHOLE)
            .any(|r| fold_key(r, *one) == k)
    }) {
        return Some("is reserved for the system");
    }
    let brand = spoof_key(BRAND);
    match field {
        Field::Name => (key.starts_with(brand.as_str())
            || phonetic_key(text).starts_with(phonetic_key(BRAND).as_str()))
        .then_some("may not start with `gorca` (or sound like it)"),
        Field::Author => (key == brand || author_word_hit(text)).then_some("may not be `gorca`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_escapes_and_bidi_are_made_visible() {
        let evil = "ok\u{1b}[2J\u{1b}]0;x\u{7}\u{202e}gnp\u{9b}1m\u{200b}\u{7f}\n\tend";
        assert!(!display_safe(evil));
        let s = sanitize(evil);
        assert!(display_safe(&s), "{s:?}");
        assert!(s.contains("\\u{1b}[2J") && s.contains("\\u{202e}") && s.contains("\\u{9b}"));
        assert!(s.contains("\\u{a}") && s.contains("\\u{9}") && !s.contains('\n'));
        assert_eq!(sanitize_lines("a\nb\u{1b}"), "a\nb\\u{1b}");
        // Ordinary text of any script is untouched.
        for ok in [
            "Telegram",
            "\u{43f}\u{440}\u{438}\u{432}\u{435}\u{442}",
            "\u{65e5}\u{672c}\u{8a9e} (a)",
        ] {
            assert_eq!(sanitize(ok), ok);
        }
    }

    #[test]
    fn identity_strings_are_ascii_with_a_small_punctuation_set() {
        for good in ["Telegram Web", "Jane O'Neil-Smith", "A.B. (Acme) & Co_2"] {
            assert!(ascii_identity(good), "{good}");
        }
        for bad in [
            "Телеграм",
            "Gorcá",
            "ｇｏｒｃａ",
            "g\u{200b}orca",
            "a\tb",
            "a\nb",
            "caf\u{e9}",
            "x\u{a0}y",
            "a/b",
            "a:b",
            "a;b",
            "<b>",
            "a\u{0}b",
            "日本語",
        ] {
            assert!(!ascii_identity(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_key_ignores_case_separators_and_ascii_look_alikes() {
        let k = spoof_key("gorca");
        for same in ["GORCA", "g-o-r-c-a", "g.o r_c'a", "G0rca", "Gorca"] {
            assert_eq!(spoof_key(same), k, "{same}");
        }
        assert_eq!(spoof_key("Syste rn"), spoof_key("System"));
        assert_eq!(spoof_key("Systern"), spoof_key("System"));
        assert_eq!(spoof_key("vvarning"), spoof_key("Warning"));
        assert_eq!(spoof_key("Err0r"), spoof_key("Error"));
        assert_eq!(spoof_key("1ogin"), spoof_key("login"));
        assert_ne!(spoof_key("Telegram"), k);
    }

    #[test]
    fn reserved_names_and_the_brand_prefix_apply_to_a_name() {
        for n in [
            "System",
            "GNOME Shell",
            "gnome-shell",
            "Screen  Reader",
            "Err0r",
            "Passw0rd",
            "Gorca",
            "gorca helper",
            "G0rca Tools",
            "g.o.r.c.a",
            "GorcaSoft",
            "Go RCA Tools",
            "Gorka Tools",
            "GORQA",
            "Gorcka",
            "G0rka",
            "gorrka helper",
            "Gorkka",
            "Ghorka",
            "Gorkha",
            "System Alert",
            "Security Warning",
            "Password Manager",
            "GNOME Settings",
            "Warn1ng",
            "Not1fication",
            "Orca",
            "NVDA Helper",
            "Oshibka",
            "Parol",
            "Sistema",
            "NotificationCenter",
            "Err0r Tracker",
            "5ystem Tools",
        ] {
            assert!(attribution_conflict(Field::Name, n).is_some(), "name {n}");
        }
        for n in [
            "Helpdesk Assistant",
            "Systems Monitor",
            "Shellfish Market",
            "Telegram Web",
            "Gordon Tools",
            "Gorilla",
            "Gorge Viewer",
            "Systems Monitor",
            "Rootkit Scanner",
            "Orcas Tools",
            "Telegram Helper",
            "Help Center",
            "Settings Sync",
            "About Time",
        ] {
            assert_eq!(attribution_conflict(Field::Name, n), None, "name {n}");
        }
    }

    /// An author is "multi-word" by the same segmenter the word-run check uses, so separators and
    /// CamelCase cannot hide a reserved run; a single segment (a surname) only meets the whole-key lists.
    #[test]
    fn separators_and_camel_case_do_not_hide_a_reserved_author_run() {
        for a in ["GNOME-Shell", "Gnome_Shell", "GnomeShell", "System.Alert"] {
            assert!(
                attribution_conflict(Field::Author, a).is_some(),
                "author {a}"
            );
        }
        for a in ["Gorcakova", "O'Brien", "Jane Doe"] {
            assert_eq!(attribution_conflict(Field::Author, a), None, "author {a}");
        }
    }

    #[test]
    fn an_author_is_judged_by_whole_words_so_surnames_pass() {
        for a in [
            "Gorca",
            "gorca",
            "G.O.R.C.A",
            "Jane gorca",
            "Gorca Soft",
            "GorcaSoft",
            "SoftGorca",
            "gorcaSoft",
            "Gorca-Soft",
            "System",
        ] {
            assert!(
                attribution_conflict(Field::Author, a).is_some(),
                "author {a}"
            );
        }
        for a in [
            "Jane Doe",
            "Gorka Etxeberria",
            "Gorkov",
            "Lukas Gorcakov",
            "Gorcakova Jana",
            "Jana Gorcakova-Novak",
            "Gorcaru",
            "Gorka Etxeberria",
        ] {
            assert_eq!(attribution_conflict(Field::Author, a), None, "author {a}");
        }
    }
}
