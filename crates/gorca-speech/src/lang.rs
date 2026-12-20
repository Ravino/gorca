// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-segment language and voice selection (M12, ADR-0010 section 4).
//!
//! One utterance is split into **runs** by content language: an explicit `lang` tag on a segment
//! (or the utterance) decides its language; untagged text is classified by script (Cyrillic vs
//! Latin runs, with a minimum run length so a single foreign letter does not flap the voice).
//! Languages without a configured voice fall back to the default voice. The resulting language
//! and voice are overrides on the existing `Verbalized`/`VoiceRef` fields, so a single-language
//! utterance produces exactly one `Speak` and the clients add nothing to the hot path.

use std::sync::Arc;

use gorca_model::{SegmentKind, Utterance};
use gorca_output_api::{LangVoice, VoiceSetup};
use smallvec::SmallVec;

/// A run of letters of another script switches the language only when it has at least this many
/// letters (`I` or `a` inside Russian text stays Russian; `ls`, `OK` or a word switches).
pub const MIN_SCRIPT_RUN: usize = 2;

/// Bound on pieces of one utterance. Alternating scripts cannot make the lane send an unbounded
/// chain of server messages; further text joins the last run.
pub const MAX_PARTS: usize = 16;

/// Where a language is spoken: its normalized tag and, when it differs from the configured
/// default voice, the voice to use. `None` fields mean "leave the configured setup alone".
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Resolved {
    pub lang: Option<Arc<str>>,
    pub voice: Option<Arc<str>>,
}

/// One spoken run of an utterance: contiguous text with one language and voice. `tag` is the
/// normalized run language (even when the lane needs no override), used by dictionaries and
/// symbol tables.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpeechRun {
    pub text: Arc<str>,
    pub tag: Arc<str>,
    pub lang: Option<Arc<str>>,
    pub voice: Option<Arc<str>>,
}

impl SpeechRun {
    pub fn resolved(&self) -> Resolved {
        Resolved {
            lang: self.lang.clone(),
            voice: self.voice.clone(),
        }
    }
}

/// The language/voice plan built once from the speech settings (cached by the lane, never
/// rebuilt per utterance).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LangPlan {
    auto_switch: bool,
    default_lang: Arc<str>,
    default_voice: Arc<str>,
    voices: Vec<(Arc<str>, Arc<str>)>,
}

impl Default for LangPlan {
    fn default() -> Self {
        Self {
            auto_switch: false,
            default_lang: Arc::from("en"),
            default_voice: Arc::from(""),
            voices: Vec::new(),
        }
    }
}

impl LangPlan {
    /// Build the plan from the configured voice setup. `VoiceSetup::auto_switch` off (the
    /// default) keeps one language and voice for everything, as before M12. With it on, only a
    /// language with a configured `[speech] voices` entry switches; text in an unmapped
    /// language keeps the configured default setup.
    pub fn from_setup(setup: &VoiceSetup) -> Self {
        let default_lang = normalize_tag(&setup.language).unwrap_or_else(|| Arc::from("en"));
        let default_voice: Arc<str> = Arc::from(setup.voice.trim());
        let mut voices: Vec<(Arc<str>, Arc<str>)> = Vec::new();
        for LangVoice { language, voice } in &setup.voices {
            let Some(lang) = normalize_tag(language) else {
                continue;
            };
            let voice = voice.trim();
            if voice.is_empty() || voices.iter().any(|(l, _)| *l == lang) {
                continue;
            }
            voices.push((lang, Arc::from(voice)));
        }
        Self {
            auto_switch: setup.auto_switch,
            default_lang,
            default_voice,
            voices,
        }
    }

    pub fn auto_switch(&self) -> bool {
        self.auto_switch
    }

    pub fn default_lang(&self) -> &str {
        &self.default_lang
    }

    pub fn default_voice(&self) -> &str {
        &self.default_voice
    }

    /// The voice M12 resolves for a run: its override, else the configured default voice; `None`
    /// when empty (D3 dictionary lookup).
    pub fn effective_voice<'a>(&'a self, run: &'a SpeechRun) -> Option<&'a str> {
        let voice = run.voice.as_deref().unwrap_or(self.default_voice.as_ref());
        (!voice.is_empty()).then_some(voice)
    }

    /// Resolve the configured default language itself (a per-language voice for it may exist).
    pub fn resolve_base(&self) -> Resolved {
        if !self.auto_switch {
            return Resolved::default();
        }
        Resolved {
            lang: None,
            voice: self.voice_override(&self.default_lang),
        }
    }

    /// Resolve a language tag. Language switching happens only when the user configured a
    /// `[speech] voices` entry for the tag: `lang` and `voice` are overrides only then. A language
    /// without a configured entry keeps the default language and its resolved voice (as before
    /// M12), so `SET LANGUAGE` is never sent for an unmapped language. A tag that differs only by
    /// region from the default language keeps the base language and may select a configured
    /// voice for it.
    pub fn resolve_tag(&self, tag: &str) -> Resolved {
        if !self.auto_switch {
            return Resolved::default();
        }
        let Some(tag) = normalize_tag(tag) else {
            return self.resolve_base();
        };
        if same_primary(&tag, &self.default_lang) {
            return Resolved {
                lang: None,
                voice: self.voice_override(&tag),
            };
        }
        match self.voice_for(&tag) {
            Some(voice) => Resolved {
                lang: Some(Arc::clone(&tag)),
                voice: (voice.as_ref() != self.default_voice.as_ref()).then(|| Arc::clone(voice)),
            },
            None => self.resolve_base(),
        }
    }

    fn voice_override(&self, tag: &str) -> Option<Arc<str>> {
        self.voice_for(tag)
            .filter(|v| v.as_ref() != self.default_voice.as_ref())
            .cloned()
    }

    fn voice_for(&self, tag: &str) -> Option<&Arc<str>> {
        let primary = primary(tag);
        self.voices
            .iter()
            .find(|(lang, _)| &**lang == tag)
            .or_else(|| {
                self.voices
                    .iter()
                    .find(|(lang, _)| primary_subtag(lang) == primary)
            })
            .map(|(_, voice)| voice)
    }
}

/// Normalize a BCP-47 tag to lower case with `-` separators; `None` for an empty, too long or
/// malformed tag. The same shape `LangTags` accepts in `gorca-present-ir`.
pub fn normalize_tag(tag: &str) -> Option<Arc<str>> {
    let t = tag.trim();
    let ok = !t.is_empty()
        && t.len() <= 35
        && t.split(['-', '_']).all(|sub| {
            (1..=8).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    if !ok {
        return None;
    }
    Some(Arc::from(t.replace('_', "-").to_ascii_lowercase()))
}

fn primary(tag: &str) -> &str {
    tag.split('-').next().unwrap_or(tag)
}

fn primary_subtag(tag: &str) -> &str {
    primary(tag)
}

fn same_primary(a: &str, b: &str) -> bool {
    primary(a) == primary(b)
}

/// The script a language is written in: Cyrillic languages are Cyrillic, everything else is
/// treated as Latin (so Latin text keeps an unknown default language instead of switching to
/// `en`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Script {
    Latin,
    Cyrillic,
    Greek,
    Other,
    Neutral,
}

fn script_of_lang(tag: &str) -> Script {
    match primary(tag) {
        "ru" | "uk" | "be" | "bg" | "sr" | "mk" | "kk" | "ky" | "mn" | "tg" | "tt" | "ba"
        | "cv" | "ce" | "udm" | "sah" | "ab" | "av" | "kv" | "os" | "kbd" | "ady" | "xal"
        | "bua" | "myv" | "mdf" | "koi" | "kom" | "tyv" | "alt" => Script::Cyrillic,
        "el" | "grc" | "gre" => Script::Greek,
        _ => Script::Latin,
    }
}

fn script_lang(script: Script) -> Option<&'static str> {
    match script {
        Script::Latin => Some("en"),
        Script::Cyrillic => Some("ru"),
        Script::Greek => Some("el"),
        Script::Other | Script::Neutral => None,
    }
}

/// The script class of one character. Only letters carry a script; digits, punctuation, spaces,
/// symbols and combining marks are neutral and stay with the run before them.
fn char_script(c: char) -> Script {
    if !c.is_alphabetic() {
        return Script::Neutral;
    }
    let u = c as u32;
    if (0x0400..=0x052F).contains(&u)
        || (0x1C80..=0x1C8F).contains(&u)
        || (0x2DE0..=0x2DFF).contains(&u)
        || (0xA640..=0xA69F).contains(&u)
    {
        return Script::Cyrillic;
    }
    if (0x0370..=0x03FF).contains(&u) || (0x1F00..=0x1FFF).contains(&u) {
        return Script::Greek;
    }
    if c.is_ascii_alphabetic()
        || (0x00C0..=0x024F).contains(&u)
        || (0x1D00..=0x1D7F).contains(&u)
        || (0x1E00..=0x1EFF).contains(&u)
        || (0x2C60..=0x2C7F).contains(&u)
        || (0xA720..=0xA7FF).contains(&u)
        || (0xAB30..=0xAB6F).contains(&u)
        || (0xFB00..=0xFB06).contains(&u)
    {
        return Script::Latin;
    }
    Script::Other
}

struct Group {
    /// Byte index of the group's first letter.
    first: usize,
    class: Script,
    letters: usize,
}

struct ScriptPiece<'a> {
    text: &'a str,
    lang: Arc<str>,
}

/// Split untagged text into script runs. A group of letters of the same script merges across
/// neutral characters (`don't`, `hello, world`), and the neutral characters after a group stay
/// with it; leading neutral characters belong to the first group.
fn script_runs<'a>(text: &'a str, start: &Arc<str>) -> Vec<ScriptPiece<'a>> {
    let mut groups: Vec<Group> = Vec::new();
    for (i, c) in text.char_indices() {
        let class = char_script(c);
        if class == Script::Neutral {
            continue;
        }
        match groups.last_mut() {
            Some(g) if g.class == class => g.letters += 1,
            _ => groups.push(Group {
                first: i,
                class,
                letters: 1,
            }),
        }
    }
    if groups.is_empty() {
        return vec![ScriptPiece {
            text,
            lang: Arc::clone(start),
        }];
    }
    let mut current = Arc::clone(start);
    let mut decisions: Vec<Arc<str>> = Vec::with_capacity(groups.len());
    for g in &groups {
        if g.class != Script::Other
            && g.class != script_of_lang(&current)
            && g.letters >= MIN_SCRIPT_RUN
            && let Some(candidate) = script_lang(g.class)
            && !same_primary(&current, candidate)
        {
            current = Arc::from(candidate);
        }
        decisions.push(Arc::clone(&current));
    }
    let mut out: Vec<ScriptPiece<'_>> = Vec::new();
    let mut start_at = 0;
    let mut lang = Arc::clone(&decisions[0]);
    for (i, g) in groups.iter().enumerate().skip(1) {
        if decisions[i] != lang {
            out.push(ScriptPiece {
                text: &text[start_at..g.first],
                lang,
            });
            start_at = g.first;
            lang = Arc::clone(&decisions[i]);
        }
    }
    out.push(ScriptPiece {
        text: &text[start_at..],
        lang,
    });
    out
}

struct Builder {
    out: Vec<(String, Arc<str>, Resolved)>,
}

impl Builder {
    fn separator(&mut self, sep: &str) {
        if let Some((text, _, _)) = self.out.last_mut() {
            text.push_str(sep);
        }
    }

    fn push(&mut self, text: &str, tag: Arc<str>, resolved: Resolved) {
        let at_cap = self.out.len() >= MAX_PARTS;
        // Adjacent runs with the same lane overrides (no override at all when no configured
        // language matches) are one Speak, exactly as before M12. The tag of the first run is
        // kept for diagnostics; the lane only sees `resolved`.
        if let Some((last_text, _, last_resolved)) = self.out.last_mut()
            && (*last_resolved == resolved || at_cap)
        {
            last_text.push_str(text);
            return;
        }
        self.out.push((text.to_owned(), tag, resolved));
    }
}

/// Split one piece of text into language runs using the M12 rules: `base_tag` is the starting
/// language; with automatic switching on, runs of another script with at least `MIN_SCRIPT_RUN`
/// letters switch (Latin <-> Cyrillic), and each run carries the resolved lane override, its
/// actual normalized tag and its voice. Neighbouring pieces with the same tag and resolution are
/// merged, and the result is capped at `MAX_PARTS`.
pub fn split_runs(text: &str, base_tag: &str, plan: &LangPlan) -> SmallVec<[SpeechRun; 2]> {
    let base = normalize_tag(base_tag).unwrap_or_else(|| Arc::clone(&plan.default_lang));
    let mut out: Vec<(String, Arc<str>, Resolved)> = Vec::new();
    let mut push = |part: &str, tag: Arc<str>, resolved: Resolved| {
        let at_cap = out.len() >= MAX_PARTS;
        if let Some((last_text, last_tag, last_resolved)) = out.last_mut()
            && ((*last_resolved == resolved && *last_tag == tag) || at_cap)
        {
            last_text.push_str(part);
            return;
        }
        out.push((part.to_owned(), tag, resolved));
    };
    if plan.auto_switch {
        for piece in script_runs(text, &base) {
            let resolved = plan.resolve_tag(&piece.lang);
            push(piece.text, Arc::clone(&piece.lang), resolved);
        }
    } else {
        push(text, base, plan.resolve_base());
    }
    out.into_iter()
        .map(|(text, tag, resolved)| SpeechRun {
            text: Arc::from(text),
            tag,
            lang: resolved.lang,
            voice: resolved.voice,
        })
        .collect()
}

/// Split an utterance into runs that the speech lane speaks one after another. With automatic
/// switching off, or with no segment in another language, this returns exactly one run holding
/// the old comma/sentence joined text.
pub fn runs(u: &Utterance, plan: &LangPlan) -> SmallVec<[SpeechRun; 2]> {
    let mut b = Builder { out: Vec::new() };
    let base_start = normalize_tag(u.lang.as_deref().unwrap_or(&plan.default_lang))
        .unwrap_or_else(|| Arc::clone(&plan.default_lang));
    let mut first = true;
    for seg in &u.segments {
        if seg.text.is_empty() {
            continue;
        }
        if !first {
            b.separator(if seg.kind == SegmentKind::Description {
                ". "
            } else {
                ", "
            });
        }
        first = false;
        if !plan.auto_switch {
            b.push(&seg.text, Arc::clone(&base_start), plan.resolve_base());
            continue;
        }
        if let Some(tag) = seg.lang() {
            let norm = normalize_tag(&tag).unwrap_or_else(|| Arc::clone(&plan.default_lang));
            b.push(&seg.text, norm, plan.resolve_tag(&tag));
            continue;
        }
        for run in split_runs(&seg.text, &base_start, plan) {
            b.push(&run.text, Arc::clone(&run.tag), run.resolved());
        }
    }
    if b.out.is_empty() {
        b.push("", Arc::clone(&plan.default_lang), plan.resolve_base());
    }
    b.out
        .into_iter()
        .map(|(text, tag, resolved)| SpeechRun {
            text: Arc::from(text),
            tag,
            lang: resolved.lang,
            voice: resolved.voice,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_model::speech::SegmentKind;
    use gorca_model::{Epoch, Prio, Segment, UttId};

    fn plan(lang: &str, voice: &str, auto: bool, voices: &[(&str, &str)]) -> LangPlan {
        LangPlan::from_setup(&VoiceSetup {
            language: Arc::from(lang),
            output_module: Arc::from(""),
            voice: Arc::from(voice),
            voices: voices
                .iter()
                .map(|(l, v)| LangVoice {
                    language: Arc::from(*l),
                    voice: Arc::from(*v),
                })
                .collect(),
            auto_switch: auto,
        })
    }

    fn utt(segments: &[(&str, Option<&str>)]) -> Utterance {
        Utterance {
            id: UttId(1),
            segments: segments
                .iter()
                .map(|(t, l)| Segment::new(Arc::from(*t), SegmentKind::Text).with_lang(*l))
                .collect(),
            lang: None,
            epoch: Epoch(1),
            prio: Prio::Text,
            may_refine: false,
            survives_focus_change: false,
            ttl_secs: 0,
            refines: None,
        }
    }

    fn parts(u: &Utterance, p: &LangPlan) -> Vec<(String, Option<String>, Option<String>)> {
        runs(u, p)
            .into_iter()
            .map(|r| {
                (
                    r.text.to_string(),
                    r.lang.map(|x| x.to_string()),
                    r.voice.map(|x| x.to_string()),
                )
            })
            .collect()
    }

    #[test]
    fn mixed_scripts_split_and_a_configured_voice_is_used() {
        let p = plan("ru", "ru-voice", true, &[("en", "en-us")]);
        let u = utt(&[("Привет, world", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("Привет, ".to_owned(), None, None),
                (
                    "world".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
            ]
        );
    }

    #[test]
    fn a_language_without_a_configured_voice_keeps_the_default_setup() {
        let p = plan("ru", "ru-voice", true, &[]);
        let u = utt(&[("Привет, world", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![("Привет, world".to_owned(), None, None)]
        );
    }

    #[test]
    fn a_voice_equal_to_the_default_needs_no_override() {
        let p = plan("ru", "same", true, &[("en", "same")]);
        let u = utt(&[("Привет world", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("Привет ".to_owned(), None, None),
                ("world".to_owned(), Some("en".to_owned()), None),
            ]
        );
    }

    #[test]
    fn a_single_letter_of_another_script_does_not_flap_the_voice() {
        let p = plan("ru", "", true, &[("en", "en-us")]);
        let u = utt(&[("Привет a мир", None)]);
        assert_eq!(parts(&u, &p), vec![("Привет a мир".to_owned(), None, None)]);
        let u = utt(&[("Кот и dog", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("Кот и ".to_owned(), None, None),
                (
                    "dog".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
            ]
        );
    }

    #[test]
    fn code_and_urls_switch_to_the_english_voice_in_russian_text() {
        let p = plan("ru", "ru-voice", true, &[("en", "en-us")]);
        let u = utt(&[("запусти cd /etc/passwd", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("запусти ".to_owned(), None, None),
                (
                    "cd /etc/passwd".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
            ]
        );
        let u = utt(&[("открой https://example.com/путь", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("открой ".to_owned(), None, None),
                (
                    "https://example.com/".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
                ("путь".to_owned(), None, None),
            ]
        );
    }

    #[test]
    fn english_default_switches_to_russian_for_a_cyrillic_run() {
        let p = plan("en", "en-voice", true, &[("ru", "ru-voice")]);
        let u = utt(&[("Hello, мир!", None)]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("Hello, ".to_owned(), None, None),
                (
                    "мир!".to_owned(),
                    Some("ru".to_owned()),
                    Some("ru-voice".to_owned())
                ),
            ]
        );
    }

    #[test]
    fn neutral_text_stays_in_the_default_language() {
        let p = plan("ru", "ru-voice", true, &[("en", "en-us")]);
        assert_eq!(
            parts(&utt(&[("123 -- 456", None)]), &p),
            vec![("123 -- 456".to_owned(), None, None)]
        );
        assert_eq!(
            parts(&utt(&[("", None)]), &p),
            vec![(String::new(), None, None)]
        );
    }

    #[test]
    fn an_explicit_segment_language_wins_over_the_script() {
        let p = plan("ru", "ru-voice", true, &[("en", "en-us")]);
        let u = utt(&[("Привет", None), ("hello", Some("en")), ("мир", Some("ru"))]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("Привет, ".to_owned(), None, None),
                (
                    "hello, ".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
                ("мир".to_owned(), None, None),
            ]
        );
        assert_eq!(
            runs(&u, &p)
                .iter()
                .map(|r| r.tag.as_ref())
                .collect::<Vec<_>>(),
            vec!["ru", "en", "ru"]
        );
    }

    #[test]
    fn explicit_tags_merge_neighbours_with_the_same_resolution() {
        let p = plan("ru", "ru-voice", true, &[("en", "en-us")]);
        let u = utt(&[("a", Some("ru")), ("b", Some("ru")), ("c", Some("en"))]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("a, b, ".to_owned(), None, None),
                (
                    "c".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
            ]
        );
    }

    #[test]
    fn auto_switch_off_keeps_one_default_voice() {
        let p = plan("ru", "ru-voice", false, &[("en", "en-us")]);
        let u = utt(&[("Привет, world", Some("en"))]);
        assert_eq!(
            parts(&u, &p),
            vec![("Привет, world".to_owned(), None, None)]
        );
    }

    #[test]
    fn a_per_language_voice_for_the_default_language_is_used() {
        let p = plan("ru", "ru-voice", true, &[("ru-RU", "ru-alt")]);
        assert_eq!(
            parts(&utt(&[("Привет", None)]), &p),
            vec![("Привет".to_owned(), None, Some("ru-alt".to_owned()))]
        );
    }

    #[test]
    fn tags_are_normalized_and_malformed_ones_fall_back() {
        assert_eq!(&*normalize_tag(" EN_us ").unwrap(), "en-us");
        assert!(normalize_tag("").is_none());
        assert!(normalize_tag("a b").is_none());
        let p = plan("ru-RU", "", true, &[("EN_us", "en-us")]);
        let u = utt(&[("world", Some("en_US"))]);
        assert_eq!(
            parts(&u, &p),
            vec![(
                "world".to_owned(),
                Some("en-us".to_owned()),
                Some("en-us".to_owned())
            )]
        );
    }

    #[test]
    fn text_is_preserved_and_descriptions_keep_their_sentence_break() {
        let p = plan("ru", "", true, &[]);
        let mut u = utt(&[("Имя", None), ("world", None)]);
        u.segments[1].kind = SegmentKind::Description;
        assert_eq!(parts(&u, &p), vec![("Имя. world".to_owned(), None, None)]);
        let p = plan("ru", "", true, &[("en", "en-us")]);
        assert_eq!(
            parts(&u, &p),
            vec![
                ("Имя. ".to_owned(), None, None),
                (
                    "world".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
            ]
        );
    }

    #[test]
    fn hostile_alternation_is_capped_at_max_parts() {
        let p = plan("ru", "", true, &[("en", "en-us")]);
        let text = "да no ".repeat(MAX_PARTS * 2);
        let u = utt(&[(text.as_str(), None)]);
        let got = runs(&u, &p);
        assert_eq!(got.len(), MAX_PARTS);
        let joined: String = got.iter().map(|r| r.text.as_ref()).collect();
        assert_eq!(joined, text);
    }

    #[test]
    fn an_utterance_language_is_the_starting_language() {
        let p = plan("ru", "", true, &[("en", "en-us")]);
        let mut u = utt(&[("hello", None)]);
        u.lang = Some(Arc::from("en"));
        assert_eq!(
            parts(&u, &p),
            vec![(
                "hello".to_owned(),
                Some("en".to_owned()),
                Some("en-us".to_owned())
            )]
        );
        let mut u = utt(&[("hello, мир", None)]);
        u.lang = Some(Arc::from("en"));
        assert_eq!(
            parts(&u, &p),
            vec![
                (
                    "hello, ".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
                ("мир".to_owned(), None, None),
            ]
        );
    }

    #[test]
    fn a_mixed_line_keeps_every_character_and_switches_only_configured_voices() {
        let text = "Gorca отказан по несовпадению digest — про Orca Super+Alt+S";
        let p = plan("ru", "", true, &[("en", "en-us")]);
        let got = runs(&utt(&[(text, None)]), &p);
        let joined: String = got.iter().map(|r| r.text.as_ref()).collect();
        assert_eq!(joined, text, "no character may be lost in a language split");
        assert_eq!(
            got.iter()
                .filter(|r| r.lang.as_deref() == Some("en"))
                .count(),
            3,
            "{got:?}"
        );
        assert!(
            got.iter()
                .all(|r| r.voice.is_none() || r.voice.as_deref() == Some("en-us"))
        );
        assert!(got.iter().all(|r| r.lang.as_deref() != Some("el")));

        // No configured voices: exactly one Speak with the configured setup (pre-M12).
        let p0 = plan("ru", "ru-voice", true, &[]);
        let got0 = runs(&utt(&[(text, None)]), &p0);
        assert_eq!(got0.len(), 1);
        assert_eq!(&*got0[0].text, text);
        assert_eq!(got0[0].lang, None);
        assert_eq!(got0[0].voice, None);

        // Switching off: one Speak with the configured setup too.
        let p_off = plan("ru", "ru-voice", false, &[("en", "en-us")]);
        let got_off = runs(&utt(&[(text, None)]), &p_off);
        assert_eq!(got_off.len(), 1);
        assert_eq!(&*got_off[0].text, text);
        assert_eq!(got_off[0].lang, None);
        assert_eq!(got_off[0].voice, None);
    }

    #[test]
    fn latin_maps_to_english_and_greek_only_for_greek_script() {
        let p = plan("ru", "", true, &[("en", "en-us"), ("el", "el-voice")]);
        let got = parts(&utt(&[("Привет hello κόσμε", None)]), &p);
        assert_eq!(
            got,
            vec![
                ("Привет ".to_owned(), None, None),
                (
                    "hello ".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
                (
                    "κόσμε".to_owned(),
                    Some("el".to_owned()),
                    Some("el-voice".to_owned())
                ),
            ]
        );
        // Latin text never maps to Greek, even with a Greek voice configured.
        for (_, lang, _) in got.iter().filter(|(t, _, _)| t.contains("hello")) {
            assert_eq!(lang.as_deref(), Some("en"));
        }
        // A Greek run with no Greek mapping stays in the configured default setup.
        let p_en = plan("ru", "", true, &[("en", "en-us")]);
        assert_eq!(
            parts(&utt(&[("κόσμε", None)]), &p_en),
            vec![("κόσμε".to_owned(), None, None)]
        );
        // An unmapped explicit language tag does not send SET LANGUAGE either.
        let got = parts(
            &utt(&[("bonjour", Some("fr")), ("hello", Some("en"))]),
            &plan("ru", "", true, &[("en", "en-us")]),
        );
        assert_eq!(
            got,
            vec![
                ("bonjour, ".to_owned(), None, None),
                (
                    "hello".to_owned(),
                    Some("en".to_owned()),
                    Some("en-us".to_owned())
                ),
            ]
        );
    }
}
