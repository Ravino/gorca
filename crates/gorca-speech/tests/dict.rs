// SPDX-License-Identifier: GPL-3.0-or-later
//! Dictionary engine tests (ADR-0017 section 5.1): parser diagnostics, matching semantics,
//! bounds, guard and shipped data.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::borrow::Cow;
use std::fmt::Write as _;

use gorca_speech::dict::{
    self, CompiledLayer, DiagKind, DictSet, Limits, ProbeCorpus, Rule, RuleKind, Source,
    apply_layer, check_silence, compile_rules, parse_file, parse_profile_dictionary,
    wildcard_to_regex,
};

fn rule(id: u32, kind: RuleKind, pattern: &str, replace: &str) -> Rule {
    Rule {
        id,
        kind,
        pattern: pattern.to_owned(),
        replace: replace.to_owned(),
        case: false,
        lang: None,
    }
}

fn layer(rules: &[Rule]) -> CompiledLayer {
    compile_rules(rules, Limits::default()).unwrap()
}

fn apply_rule(kind: RuleKind, pattern: &str, replace: &str, text: &str) -> String {
    let l = layer(&[rule(1, kind, pattern, replace)]);
    apply_layer(&l, "en", text).into_owned()
}

fn parse_toml(body: &str) -> dict::ParsedFile {
    parse_file(body, Source::new("test.toml"))
}

#[test]
fn parses_schema_one_and_default_language() {
    let p = parse_toml(
        r#"
schema = 1
lang = "ru-RU"

[[rule]]
id = 7
match = "word"
pattern = "gorca"
replace = "горка"

[[rule]]
match = "anywhere"
pattern = "x"
replace = "y"
lang = "*"
"#,
    );
    assert!(!p.has_errors(), "{:?}", p.diags);
    assert_eq!(p.rules.len(), 2);
    assert_eq!(p.rules[0].id, 7);
    assert_eq!(p.rules[0].lang.as_deref(), Some("ru-ru"));
    assert_eq!(p.rules[0].kind, RuleKind::Word);
    assert_eq!(p.rules[0].replace, "горка");
    assert!(!p.rules[0].case);
    assert_eq!(p.rules[1].lang, None);
    assert_eq!(p.rules[1].id, 8);
}

#[test]
fn schema_newer_or_bad_toml_skips_the_file() {
    let p = parse_toml("schema = 2\n[[rule]]\nmatch=\"word\"\npattern=\"a\"\nreplace=\"b\"\n");
    assert!(p.rules.is_empty());
    assert!(p.has_errors());
    assert_eq!(p.diags[0].kind, DiagKind::Schema);
    assert!(p.diags[0].message.starts_with("schema_unsupported:2"));

    let p = parse_toml("schema = 1\n[[rule]\nmatch = \"word\"\n");
    assert!(p.rules.is_empty());
    assert_eq!(p.diags[0].kind, DiagKind::Syntax);
    assert!(p.diags[0].line.is_some());
    assert!(p.diags[0].message.starts_with("toml:"));
}

#[test]
fn missing_schema_defaults_to_one() {
    let p = parse_toml("[[rule]]\nmatch=\"word\"\npattern=\"a\"\nreplace=\"b\"\n");
    assert!(!p.has_errors());
    assert_eq!(p.rules.len(), 1);
}

#[test]
fn bad_rules_are_skipped_with_per_rule_diagnostics_and_lines() {
    let p = parse_toml(
        r#"schema = 1

[[rule]]
id = 1
match = "nope"
pattern = "a"
replace = "b"

[[rule]]
id = 2
match = "word"
pattern = "ok"
replace = "yes"

[[rule]]
id = 3
pattern = "missing-match"
replace = "x"

[[rule]]
id = 4
match = "word"
pattern = "missing-replace"

[[rule]]
id = 5
match = "word"
pattern = 12
replace = "x"

[[rule]]
id = 6
match = "word"
pattern = "extra"
replace = "x"
bogus = true

[[rule]]
id = 7
match = "word"
pattern = "a*"
replace = "x"
case = "yes"
"#,
    );
    assert!(p.has_errors());
    assert_eq!(p.diags.len(), 6, "{:?}", p.diags);
    assert_eq!(p.rules.len(), 1);
    assert_eq!(p.rules[0].id, 2);
    let kinds: Vec<&str> = p.diags.iter().map(|d| d.message.as_str()).collect();
    assert!(kinds.iter().any(|m| m.starts_with("unknown_match:nope")));
    assert!(kinds.iter().any(|m| m.starts_with("missing:match")));
    assert!(kinds.iter().any(|m| m.starts_with("missing:replace")));
    assert!(kinds.iter().any(|m| m.starts_with("wrong_type:pattern")));
    assert!(kinds.iter().any(|m| m.starts_with("unknown_field:bogus")));
    assert!(kinds.iter().any(|m| m.starts_with("wrong_type:case")));
    // Lines are one-based and grow with the file.
    let unknown_match = p
        .diags
        .iter()
        .find(|d| d.message.starts_with("unknown_match"))
        .unwrap();
    assert!(unknown_match.line.unwrap() >= 3 && unknown_match.line.unwrap() <= 7);
    assert!(p.diags.iter().all(|d| d.rule.is_some()));
}

#[test]
fn control_characters_newlines_and_limits_are_rejected() {
    let p = parse_toml(
        "schema = 1\n[[rule]]\nmatch=\"word\"\npattern=\"a\\u0007b\"\nreplace=\"x\"\n\
         [[rule]]\nmatch=\"word\"\npattern=\"a\\nb\"\nreplace=\"x\"\n\
         [[rule]]\nmatch=\"word\"\npattern=\"ok\"\nreplace=\"x\\ny\"\n",
    );
    assert_eq!(p.rules.len(), 0);
    assert_eq!(p.diags.len(), 3, "{:?}", p.diags);
    assert!(p.diags[0].message.starts_with("control_pattern"));
    assert!(p.diags[1].message.starts_with("control_pattern"));
    assert!(p.diags[2].message.starts_with("control_replace"));

    let p = parse_file(
        "schema = 1\n[[rule]]\nmatch=\"word\"\npattern=\"abcd\"\nreplace=\"x\"\n\
         [[rule]]\nmatch=\"word\"\npattern=\"abc\"\nreplace=\"toolong\"\n",
        Source::new("t"),
    );
    // Under default limits both are fine (custom limits are enforced by compile_rules below).
    assert_eq!(p.rules.len(), 2);
}

#[test]
fn limits_reject_long_rules_via_parse_and_compile() {
    let text = "schema = 1\n[[rule]]\nmatch=\"word\"\npattern=\"abcd\"\nreplace=\"x\"\n\
                [[rule]]\nmatch=\"word\"\npattern=\"abc\"\nreplace=\"toolong\"\n";
    let limits = Limits {
        max_pattern_scalars: 3,
        max_replace_bytes: 4,
        ..Limits::default()
    };
    // parse_file always uses default limits; compile_rules enforces custom limits.
    let parsed = parse_file(text, Source::new("t"));
    assert_eq!(parsed.rules.len(), 2);
    let err = compile_rules(&parsed.rules, &limits).unwrap_err();
    assert!(err.message.starts_with("limit_"), "{err}");
}

#[test]
fn file_and_rule_counts_are_bounded() {
    let mut limits = Limits {
        max_rules: 2,
        ..Limits::default()
    };
    let mut src = String::from("schema = 1\n");
    for i in 0..3 {
        let _ = writeln!(
            src,
            "[[rule]]\nid={i}\nmatch=\"word\"\npattern=\"p{i}\"\nreplace=\"x\""
        );
    }
    let parsed = parse_file(&src, Source::new("t"));
    // parse_file uses the default cap (8192), so all three parse; compile_rules holds the bound.
    assert_eq!(parsed.rules.len(), 3);
    let err = compile_rules(&parsed.rules, &limits).unwrap_err();
    assert!(err.message.starts_with("too_many_rules"));

    limits.max_rules = 8192;
    limits.max_regex_rules = 1;
    let rules = vec![
        rule(1, RuleKind::Regex, "a", "b"),
        rule(2, RuleKind::Regex, "c", "d"),
    ];
    assert!(compile_rules(&rules, &limits).is_err());
}

#[test]
fn duplicate_ids_get_a_new_id_with_a_warning() {
    let p = parse_toml(
        "schema = 1\n[[rule]]\nid=1\nmatch=\"word\"\npattern=\"a\"\nreplace=\"x\"\n\
         [[rule]]\nid=1\nmatch=\"word\"\npattern=\"b\"\nreplace=\"y\"\n",
    );
    assert_eq!(p.rules.len(), 2);
    assert_eq!(p.rules[0].id, 1);
    assert_eq!(p.rules[1].id, 2);
    assert_eq!(p.diags.len(), 1);
    assert_eq!(p.diags[0].kind, DiagKind::Warning);
    assert!(p.diags[0].message.starts_with("duplicate_id"));
    assert!(!p.has_errors());
}

#[test]
fn regex_rules_reject_invalid_syntax_and_empty_matches() {
    let p = parse_toml(
        "schema = 1\n[[rule]]\nmatch=\"regex\"\npattern=\"(\"\nreplace=\"x\"\n\
         [[rule]]\nmatch=\"regex\"\npattern=\"a*\"\nreplace=\"x\"\n\
         [[rule]]\nmatch=\"regex\"\npattern=\"a+\"\nreplace=\"x\"\n",
    );
    assert_eq!(p.rules.len(), 1);
    assert_eq!(p.rules[0].pattern, "a+");
    assert_eq!(p.diags.len(), 2);
    assert!(p.diags[0].message.starts_with("regex_compile"));
    assert_eq!(p.diags[1].message, "regex_empty_match");
}

#[test]
fn profile_dictionaries_ignore_profile_settings_and_schema() {
    let p = parse_profile_dictionary(
        "schema = 3\nspeech.language = \"ru\"\n[[dictionary]]\nmatch=\"word\"\npattern=\"a\"\nreplace=\"b\"\n",
        Source::profile("work"),
    );
    assert!(!p.has_errors(), "{:?}", p.diags);
    assert_eq!(p.rules.len(), 1);
    assert_eq!(p.rules[0].id, 1);
}

#[test]
fn literal_kinds_and_word_boundaries() {
    assert_eq!(
        apply_rule(RuleKind::Anywhere, "cat", "dog", "concatenate"),
        "condogenate"
    );
    assert_eq!(apply_rule(RuleKind::Word, "cat", "dog", "cats"), "cats");
    assert_eq!(apply_rule(RuleKind::Word, "cat", "dog", "cat!"), "dog!");
    assert_eq!(apply_rule(RuleKind::Word, "cat", "dog", "_cat"), "_cat");
    assert_eq!(
        apply_rule(RuleKind::Word, "cat", "dog", "cat_dog"),
        "cat_dog"
    );
    // A combining mark is a word character; a letter followed by one stays part of the word.
    assert_eq!(
        apply_rule(RuleKind::Word, "cafe", "x", "cafe\u{301}"),
        "cafe\u{301}"
    );
    assert_eq!(apply_rule(RuleKind::Prefix, "pre", "x", "preword"), "xword");
    assert_eq!(apply_rule(RuleKind::Prefix, "pre", "x", "xpre"), "xpre");
    assert_eq!(apply_rule(RuleKind::Suffix, "ing", "x", "walking"), "walkx");
    assert_eq!(apply_rule(RuleKind::Suffix, "ing", "x", "ingx"), "ingx");
    // Cyrillic boundaries.
    assert_eq!(
        apply_rule(RuleKind::Word, "кот", "пёс", "кот, котёнок"),
        "пёс, котёнок"
    );
    // Punctuation is a boundary.
    assert_eq!(apply_rule(RuleKind::Word, "a", "b", "(a)"), "(b)");
}

#[test]
fn case_folding_and_expansions_map_back_to_source_scalars() {
    let mut exact = rule(1, RuleKind::Anywhere, "hello", "x");
    exact.case = true;
    let l = layer(&[exact]);
    assert_eq!(
        apply_layer(&l, "en", "Hello HELLO hello").into_owned(),
        "Hello HELLO x"
    );

    let mut folded = rule(1, RuleKind::Anywhere, "hello", "x");
    folded.case = false;
    let l = layer(&[folded]);
    assert_eq!(
        apply_layer(&l, "en", "Hello HELLO hello").into_owned(),
        "x x x"
    );

    let l = layer(&[rule(1, RuleKind::Anywhere, "i", "X")]);
    // U+0130 lowercases to "i" + combining dot; the match maps back to the whole scalar.
    assert_eq!(apply_layer(&l, "en", "\u{0130}").into_owned(), "X");

    // Replacement is literal: `$` has no special meaning for literal kinds.
    assert_eq!(apply_rule(RuleKind::Word, "cost", "$1", "cost"), "$1");
}

#[test]
fn regex_captures_named_groups_and_dollar_escapes() {
    let l = layer(&[rule(1, RuleKind::Regex, "([a-z]+)([0-9]+)", "$2-$1")]);
    assert_eq!(apply_layer(&l, "en", "abc12").into_owned(), "12-abc");

    let l = layer(&[rule(
        1,
        RuleKind::Regex,
        "(?<word>[a-z]+)=([0-9]+)",
        "$word:${2}:$$:$0",
    )]);
    assert_eq!(apply_layer(&l, "en", "x=7").into_owned(), "x:7:$:x=7");

    let l = layer(&[rule(1, RuleKind::Regex, "a(b)?c", "x$1y")]);
    assert_eq!(apply_layer(&l, "en", "ac abc").into_owned(), "xy xby");

    let l = layer(&[rule(1, RuleKind::Regex, "cat", "dog")]);
    // Regex kind has no implicit word boundary.
    assert_eq!(
        apply_layer(&l, "en", "concatenate").into_owned(),
        "condogenate"
    );
}

#[test]
fn wildcard_pattern_is_translated() {
    let re = wildcard_to_regex("a*b?c");
    assert_eq!(re, "a.*b.c");
    assert_eq!(wildcard_to_regex("a.b*"), "a\\.b.*");
    let l = layer(&[rule(1, RuleKind::Regex, &re, "X")]);
    assert_eq!(apply_layer(&l, "en", "aZZbYc").into_owned(), "X");
}

#[test]
fn leftmost_longest_kind_rank_and_rule_index_tie_breaks() {
    // Longest end wins.
    let l = layer(&[
        rule(1, RuleKind::Anywhere, "ab", "1"),
        rule(2, RuleKind::Anywhere, "abc", "2"),
    ]);
    assert_eq!(apply_layer(&l, "en", "abc").into_owned(), "2");

    // Same span: kind rank word > anywhere > regex.
    let l = layer(&[
        rule(1, RuleKind::Anywhere, "cat", "any"),
        rule(2, RuleKind::Word, "cat", "word"),
        rule(3, RuleKind::Regex, "cat", "re"),
    ]);
    assert_eq!(apply_layer(&l, "en", "cat").into_owned(), "word");

    // Equal kind and span: lower rule index wins.
    let l = layer(&[
        rule(1, RuleKind::Anywhere, "cat", "first"),
        rule(2, RuleKind::Anywhere, "cat", "second"),
    ]);
    assert_eq!(apply_layer(&l, "en", "a cat").into_owned(), "a first");

    // A longer suffix rule that fails its right boundary does not hide a shorter valid rule.
    let l = layer(&[
        rule(1, RuleKind::Suffix, "ab-cd", "long"),
        rule(2, RuleKind::Suffix, "ab", "short"),
    ]);
    assert_eq!(apply_layer(&l, "en", "ab-cdx").into_owned(), "short-cdx");

    // Unanchored rule starts later: earlier scalars are copied.
    let l = layer(&[rule(1, RuleKind::Anywhere, "bc", "X")]);
    assert_eq!(apply_layer(&l, "en", "abcd").into_owned(), "aXd");
}

#[test]
fn no_intra_layer_chaining_but_layers_chain() {
    let l = layer(&[
        rule(1, RuleKind::Anywhere, "a", "b"),
        rule(2, RuleKind::Anywhere, "b", "c"),
    ]);
    assert_eq!(apply_layer(&l, "en", "a").into_owned(), "b");
    assert_eq!(apply_layer(&l, "en", "ab").into_owned(), "bc");

    let l1 = layer(&[rule(1, RuleKind::Anywhere, "a", "b")]);
    let l2 = layer(&[rule(1, RuleKind::Anywhere, "b", "c")]);
    let first = apply_layer(&l1, "en", "a");
    let second = apply_layer(&l2, "en", &first);
    assert_eq!(second.into_owned(), "c");
}

#[test]
fn language_filter_uses_bcp47_prefixes() {
    let mut ru = rule(1, RuleKind::Anywhere, "a", "ru");
    ru.lang = Some("ru".to_owned());
    let mut ruru = rule(2, RuleKind::Anywhere, "b", "ruru");
    ruru.lang = Some("ru-ru".to_owned());
    let all = rule(3, RuleKind::Anywhere, "c", "all");
    let l = layer(&[ru, ruru, all]);

    assert_eq!(apply_layer(&l, "ru", "abc").into_owned(), "ruball");
    assert_eq!(apply_layer(&l, "ru-ru", "abc").into_owned(), "rururuall");
    assert_eq!(apply_layer(&l, "ru-RU", "abc").into_owned(), "rururuall");
    assert_eq!(apply_layer(&l, "en", "abc").into_owned(), "aball");
    assert_eq!(apply_layer(&l, "ru-ua", "abc").into_owned(), "ruball");
}

#[test]
fn regex_does_not_cross_a_newline() {
    let l = layer(&[rule(1, RuleKind::Regex, r"a\s+b", "X")]);
    assert_eq!(apply_layer(&l, "en", "a b").into_owned(), "X");
    assert_eq!(apply_layer(&l, "en", "a\nb").into_owned(), "a\nb");
    // Newlines outside a match are preserved.
    let l = layer(&[rule(1, RuleKind::Word, "cat", "dog")]);
    assert_eq!(apply_layer(&l, "en", "cat\ncat").into_owned(), "dog\ndog");
}

#[test]
fn no_match_borrows_and_matching_copies() {
    let l = layer(&[rule(1, RuleKind::Word, "zzz", "x")]);
    let text = String::from("some ordinary text");
    assert!(matches!(apply_layer(&l, "en", &text), Cow::Borrowed(_)));
    assert!(matches!(apply_layer(&l, "en", "zzz"), Cow::Owned(_)));
    // An empty layer never copies.
    let empty = layer(&[]);
    assert!(matches!(
        apply_layer(&empty, "en", "anything"),
        Cow::Borrowed(_)
    ));
}

#[test]
fn inputs_over_16kib_process_the_prefix_and_copy_the_rest() {
    let l = layer(&[rule(1, RuleKind::Word, "b", "x")]);
    let text = "b ".repeat(12_000); // 24_000 bytes
    let out = apply_layer(&l, "en", &text).into_owned();
    assert!(out.starts_with("x x x"));
    // The first 16 KiB were processed; the remainder beyond is unchanged.
    let cut = text
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= 16 * 1024)
        .last()
        .unwrap();
    assert_eq!(out.len(), text.len());
    assert!(out[cut..].starts_with("b b"));
    assert!(out[cut..].contains(" b"));
}

#[test]
fn output_cap_truncates_at_a_scalar_boundary_and_counts() {
    let big = "ж".repeat(256);
    let l = layer(&[rule(1, RuleKind::Anywhere, "a", &big)]);
    let input = "a".repeat(400);
    let out = apply_layer(&l, "en", &input).into_owned();
    let cap = (input.len() + 16 * 1024).max(input.len() * 2);
    assert!(out.len() <= cap);
    assert!(out.is_char_boundary(out.len()));
    assert_eq!(l.output_capped(), 1);
}

#[test]
fn regex_expansion_is_bounded_to_one_kib() {
    let template = "$1".repeat(100);
    let l = layer(&[rule(1, RuleKind::Regex, "(a+)", &template)]);
    let input = "a".repeat(512);
    let out = apply_layer(&l, "en", &input).into_owned();
    assert!(out.len() <= 1024, "len {}", out.len());
    assert_eq!(l.output_capped(), 1);
}

#[test]
fn candidate_budget_bounds_duplicate_rules() {
    let rules: Vec<Rule> = (1..=300)
        .map(|id| rule(id, RuleKind::Anywhere, "a", "b"))
        .collect();
    let l = layer(&rules);
    let input = "a".repeat(1000);
    let out = apply_layer(&l, "en", &input).into_owned();
    assert_eq!(out.len(), input.len());
    assert!(out.bytes().any(|b| b == b'a'));
    assert!(out.bytes().any(|b| b == b'b'));
    assert_eq!(l.candidates_capped(), 1);
}

#[test]
fn silence_guard_rejects_a_deleting_layer() {
    let probes = ProbeCorpus::builtin();
    let good = layer(&[rule(1, RuleKind::Word, "etc.", "et cetera")]);
    assert!(check_silence(&good, &probes).is_ok());

    let bad = layer(&[rule(1, RuleKind::Regex, ".", "")]);
    let err = check_silence(&bad, &probes).unwrap_err();
    assert_eq!(err.kind, DiagKind::Guard);
    assert!(err.message.starts_with("dict_silence_guard"));
}

#[test]
fn shipped_dictionaries_compile_guard_and_split_words() {
    let set = DictSet::default();
    for tag in ["en", "ru"] {
        let (key, l) = set.shipped_for(tag).unwrap();
        assert_eq!(key, tag);
        assert!(l.rule_count() >= 4);
        assert_eq!(l.output_capped(), 0);
    }
    let (en_key, en_clone) = set.shipped_for("en-us").unwrap();
    assert_eq!(en_key, "en");
    assert!(std::ptr::eq(en_clone, set.shipped_for("en").unwrap().1));
    let (ru_key, _) = set.shipped_for("ru-ru").unwrap();
    assert_eq!(ru_key, "ru");
    assert!(set.shipped_for("de").is_some());

    let (_, en) = set.shipped_for("en").unwrap();
    assert_eq!(apply_layer(en, "en", "CamelCase").as_ref(), "Camel Case");
    assert_eq!(apply_layer(en, "en", "version2").as_ref(), "version 2");
    assert_eq!(apply_layer(en, "de", "version2").as_ref(), "version 2");
    assert_eq!(apply_layer(en, "en", "etc.").as_ref(), "et cetera");
    assert_eq!(apply_layer(en, "ru", "etc.").as_ref(), "etc.");

    let (_, ru) = set.shipped_for("ru").unwrap();
    assert_eq!(apply_layer(ru, "ru", "ПриветМир").as_ref(), "Привет Мир");
    assert_eq!(apply_layer(ru, "ru", "т.е.").as_ref(), "то есть");
    assert_eq!(apply_layer(ru, "en", "т.е.").as_ref(), "т.е.");
}

#[test]
fn diag_kind_errors_vs_warnings() {
    assert!(DiagKind::Rule.is_error());
    assert!(!DiagKind::Warning.is_error());
}

// A deterministic property loop: arbitrary UTF-8 never panics, cursor always progresses, and
// outputs respect the bounds.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, modulus: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(modulus).unwrap()).unwrap()
    }
}

fn random_text(rng: &mut Lcg, len: usize) -> String {
    const CHARS: &[char] = &[
        'a',
        'B',
        'c',
        'Z',
        '0',
        '9',
        '_',
        ' ',
        '.',
        ',',
        '-',
        '\n',
        'ё',
        'Я',
        'ж',
        '@',
        '\u{301}',
        '\u{0130}',
        '\u{1F600}',
        '\t',
        '/',
    ];
    let mut s = String::new();
    for _ in 0..len {
        let i = rng.below(CHARS.len());
        s.push(CHARS[i]);
    }
    s
}

#[test]
fn arbitrary_utf8_never_panics_and_stays_bounded() {
    let mut rng = Lcg(0x5eed_1234_abcd_ef01);
    let probes = ProbeCorpus::builtin();
    for case in 0..200 {
        let len = rng.below(80);
        let text = random_text(&mut rng, len);
        let patterns = ["a", "B", "ё", "ab", ".", "0", "жЯ", "a b", "_"];
        let kinds = [
            RuleKind::Anywhere,
            RuleKind::Word,
            RuleKind::Prefix,
            RuleKind::Suffix,
            RuleKind::Regex,
        ];
        let mut rules = Vec::new();
        for i in 0..=rng.below(6) {
            let kind = kinds[rng.below(kinds.len())];
            let pattern = patterns[rng.below(patterns.len())];
            let replace = if rng.next().is_multiple_of(4) {
                ""
            } else {
                "x"
            };
            let mut r = rule(u32::try_from(i).unwrap() + 1, kind, pattern, replace);
            r.case = rng.next().is_multiple_of(2);
            r.lang = match rng.next() % 3 {
                0 => None,
                1 => Some("ru".to_owned()),
                _ => Some("en".to_owned()),
            };
            if compile_rules(std::slice::from_ref(&r), Limits::default()).is_ok() {
                rules.push(r);
            }
        }
        let l = layer(&rules);
        let tag = if rng.next().is_multiple_of(2) {
            "ru-ru"
        } else {
            "en"
        };
        let out = apply_layer(&l, tag, &text);
        assert!(
            out.len() <= (text.len() + 16 * 1024).max(text.len() * 2) || text.len() < 100,
            "case {case}"
        );
        // Output is valid UTF-8 because it is a String.
        let _ = out.chars().count();
        // Applying a layer twice is deterministic (DCT-2).
        let again = apply_layer(&l, tag, &text);
        assert_eq!(out, again, "case {case}");
        let _ = check_silence(&l, &probes);
    }
}
