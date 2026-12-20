// SPDX-License-Identifier: GPL-3.0-or-later
//! The pure speech text pipeline (ADR-0017 section 2.1): normalise, split into language runs,
//! apply the D1-D6 dictionary chain per run, then the run tag's symbol table, then join.
//!
//! The pipeline is executed on the producer side before the speech lane; it never does I/O,
//! never locks and reads an immutable snapshot through `Arc`.

use std::borrow::Cow;
use std::sync::Arc;

use smallvec::SmallVec;
use unicode_normalization::UnicodeNormalization;

use crate::dict::{self, CompiledLayer, DictSet};
use crate::lang::{LangPlan, SpeechRun, split_runs};
use crate::symbols::{SpeechLang, SymbolLayers, SymbolTables, builtin_tables};
use crate::verbalize::{How, Punct};

/// A profile contributing its D2 dictionary layer (ADR-0017 section 2.2).
pub type ProfileDictId = Arc<str>;
/// An enabled extension contributing D5 layers.
pub type ExtId = Arc<str>;

/// What dictionaries and symbol tables apply to the current focus: the active profiles in
/// precedence order (most specific first), the matching enabled extensions by id (D5 when
/// `enabled`, and S2 symbol layers), the session's D1 temporary layer, the `speech.dictionaries`
/// toggle and the safe-mode switch (shipped D6 and shipped symbol tables only, ADR-0017 DL-4).
#[derive(Clone, Debug)]
pub struct DictScope {
    pub profiles: SmallVec<[ProfileDictId; 8]>,
    pub extensions: SmallVec<[ExtId; 8]>,
    pub temp: Option<Arc<CompiledLayer>>,
    pub enabled: bool,
    /// Safe mode (or profiles disabled): no user, profile, extension or temporary data at all;
    /// only the shipped D6 dictionaries and shipped symbol tables apply.
    pub safe_mode: bool,
}

impl Default for DictScope {
    fn default() -> Self {
        Self {
            profiles: SmallVec::new(),
            extensions: SmallVec::new(),
            temp: None,
            enabled: true,
            safe_mode: false,
        }
    }
}

impl DictScope {
    pub fn new() -> Self {
        Self::default()
    }

    /// A safe-mode scope: every user/profile/extension/temp layer and symbol overlay is off;
    /// only the shipped D6 dictionaries and shipped symbol tables apply.
    pub fn off() -> Self {
        Self {
            enabled: false,
            safe_mode: true,
            ..Self::default()
        }
    }
}

/// An immutable compiled snapshot published by the config task (symbols + dictionaries).
#[derive(Clone, Debug)]
pub struct TextSnapshot {
    pub symbols: Arc<SymbolTables>,
    pub dicts: Arc<DictSet>,
}

impl Default for TextSnapshot {
    fn default() -> Self {
        Self {
            symbols: Arc::new(SymbolTables::build(&SymbolLayers::default())),
            dicts: Arc::new(DictSet::default()),
        }
    }
}

impl TextSnapshot {
    pub fn new(symbols: Arc<SymbolTables>, dicts: Arc<DictSet>) -> Self {
        Self { symbols, dicts }
    }
}

/// The per-Reader text processing state carried in `VerbalizeOpts`. `symbols` is the snapshot's
/// tables selected for `scope` once, so symbol lookups stay a small map lookup (SY-5).
#[derive(Clone, Debug)]
pub struct TextRuntime {
    pub snapshot: Arc<TextSnapshot>,
    pub scope: Arc<DictScope>,
    pub plan: LangPlan,
    pub symbols: Arc<SymbolTables>,
}

impl Default for TextRuntime {
    fn default() -> Self {
        Self {
            snapshot: Arc::new(TextSnapshot::default()),
            scope: Arc::new(DictScope::default()),
            plan: LangPlan::default(),
            symbols: Arc::new(SymbolTables::default()),
        }
    }
}

impl TextRuntime {
    pub fn new(snapshot: Arc<TextSnapshot>, scope: Arc<DictScope>, plan: LangPlan) -> Self {
        let symbols = Arc::new(snapshot.symbols.select(&scope));
        Self {
            snapshot,
            scope,
            plan,
            symbols,
        }
    }

    /// The shipped snapshot with the default plan (tests and bare users).
    pub fn shipped(plan: LangPlan) -> Self {
        Self::new(
            Arc::new(TextSnapshot::default()),
            Arc::new(DictScope::default()),
            plan,
        )
    }
}

/// Drop U+FFFC/U+FEFF (embedded-object marks and Gecko's astral phantoms) and NFC-normalise
/// (DM-3). Borrows when the input is already clean.
pub(crate) fn normalize_text(s: &str) -> Cow<'_, str> {
    let stripped: Cow<'_, str> = if s.contains(['\u{FEFF}', '\u{FFFC}']) {
        Cow::Owned(
            s.chars()
                .filter(|c| !matches!(*c, '\u{FEFF}' | '\u{FFFC}'))
                .collect(),
        )
    } else {
        Cow::Borrowed(s)
    };
    if unicode_normalization::is_nfc(&stripped) {
        stripped
    } else {
        Cow::Owned(stripped.nfc().collect())
    }
}

/// A unit made only of embedded-object marks (an inline image or link inside a paragraph): it is
/// said as "object", never as "blank".
pub(crate) fn only_objects(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| matches!(c, '\u{FFFC}' | '\u{FEFF}'))
        && s.contains('\u{FFFC}')
}

fn truncate_scalar(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
}

fn apply_chain<'a>(
    rt: &TextRuntime,
    tag: &str,
    voice: Option<&str>,
    text: &'a str,
) -> Cow<'a, str> {
    let set = &rt.snapshot.dicts;
    let (slots, skipped) = set.select_layers(&rt.scope, tag, voice);
    for label in skipped {
        tracing::warn!(layer = %label, "dictionary_layer_skipped");
    }
    if slots.is_empty() {
        return Cow::Borrowed(text);
    }
    let max_chain = dict::Limits::default().max_chain_bytes;
    let mut owned: Option<String> = None;
    for slot in slots {
        let input = owned.as_deref().unwrap_or(text);
        match dict::apply_layer(slot.layer(), tag, input) {
            Cow::Borrowed(_) => {}
            Cow::Owned(s) => owned = Some(s),
        }
        let len = owned.as_deref().map_or(text.len(), str::len);
        if len > max_chain {
            let mut s = match owned.take() {
                Some(s) => s,
                None => text.to_owned(),
            };
            truncate_scalar(&mut s, max_chain);
            set.note_chain_capped();
            owned = Some(s);
            break;
        }
    }
    match owned {
        Some(s) => Cow::Owned(s),
        None => Cow::Borrowed(text),
    }
}

/// The base table for `o`: the runtime snapshot's table for the base tag, else shipped.
pub(crate) fn base_table(o: &crate::verbalize::VerbalizeOpts) -> &crate::symbols::Table {
    match o.text.as_deref() {
        Some(rt) => rt.symbols.table_for(&o.lang.tag),
        None => builtin_tables().table_for(&o.lang.tag),
    }
}

/// The table for one character: the run-tag table when a runtime is present (no dictionaries),
/// else the shipped table of the base tag.
pub(crate) fn char_table<'a>(
    o: &'a crate::verbalize::VerbalizeOpts,
    s: &str,
) -> &'a crate::symbols::Table {
    let Some(rt) = o.text.as_deref() else {
        return builtin_tables().table_for(&o.lang.tag);
    };
    if let Some(run) = split_runs(s, &o.lang.tag, &rt.plan).first() {
        rt.symbols.table_for(&run.tag)
    } else {
        rt.symbols.table_for(&o.lang.tag)
    }
}

/// Process words, lines or running text through the pipeline. Whitespace-only input is "blank";
/// the trailing newline is dropped; a result that names nothing falls back to naming the marks
/// with the base table (VB-2).
pub(crate) fn process_runs(
    raw: &str,
    _how: How,
    punct: Punct,
    base: &SpeechLang,
    runtime: Option<&TextRuntime>,
) -> String {
    let base_symbols = match runtime {
        Some(rt) => rt.symbols.table_for(&base.tag),
        None => builtin_tables().table_for(&base.tag),
    };
    // An inline image/link mark alone is an object for every How, never "blank" (PI-1/VB-2).
    if only_objects(raw) {
        return base_symbols.object().to_owned();
    }
    let norm = normalize_text(raw);
    let s = norm.trim_end_matches(['\n', '\r']);
    if s.chars().all(char::is_whitespace) {
        return base_symbols.blank().to_owned();
    }
    let runs: SmallVec<[SpeechRun; 2]> = if let Some(rt) = runtime {
        split_runs(s, &base.tag, &rt.plan)
    } else {
        let mut v = SmallVec::new();
        v.push(SpeechRun {
            text: Arc::from(s),
            tag: Arc::clone(&base.tag),
            lang: None,
            voice: None,
        });
        v
    };
    let count = runs.len();
    let mut out = String::with_capacity(s.len() + 16);
    for (idx, run) in runs.iter().enumerate() {
        let tag = run.tag.as_ref();
        let table = match runtime {
            Some(rt) => rt.symbols.table_for(tag),
            None => builtin_tables().table_for(tag),
        };
        let dict_out: Cow<'_, str> = match runtime {
            Some(rt) => {
                let voice = rt.plan.effective_voice(run);
                apply_chain(rt, tag, voice, &run.text)
            }
            None => Cow::Borrowed(&run.text),
        };
        let said = table.process(dict_out.as_ref(), punct.rank());
        out.push_str(&said);
        if idx + 1 < count && !said.is_empty() && !dict_out.is_empty() {
            let last = dict_out.chars().next_back();
            if let Some(c) = last {
                if c == '\n' || c == '\r' {
                    if !said.ends_with(['\n', '\r']) {
                        out.push('\n');
                    }
                } else if c.is_whitespace() && !said.ends_with(char::is_whitespace) {
                    out.push(' ');
                }
            }
        }
    }
    if out.is_empty() {
        return s
            .chars()
            .filter_map(|c| base_symbols.char_name(c))
            .collect::<Vec<_>>()
            .join(" ");
    }
    out
}

/// Process a segment with a runtime: dictionaries (except for `How::Char`) and the run tag's
/// symbol table. This is the shared path for `Reader::symbolize` and presenters; the caps word
/// for a single character is applied by `Verbalizer::unit`.
pub fn apply_to_text(
    runtime: &TextRuntime,
    text: &str,
    base_tag: &str,
    how: How,
    punct: Punct,
) -> String {
    let base = SpeechLang::from_tag(base_tag);
    match how {
        How::Char => {
            let table = runtime.symbols.table_for(&base.tag);
            if only_objects(text) {
                return table.object().to_owned();
            }
            let norm = normalize_text(text);
            let s = norm.as_ref();
            let run_table = if let Some(run) = split_runs(s, &base.tag, &runtime.plan).first() {
                runtime.symbols.table_for(&run.tag)
            } else {
                table
            };
            let Some(c) = s.chars().next() else {
                return run_table.blank().to_owned();
            };
            if let Some(name) = run_table.char_name(c) {
                name.to_owned()
            } else {
                s.to_owned()
            }
        }
        How::Word | How::Line | How::Text => process_runs(text, how, punct, &base, Some(runtime)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict::{Rule, RuleKind, compile_rules};
    use crate::symbols::Lang;
    use crate::verbalize::{Caps, Verbalizer};
    use gorca_output_api::{LangVoice, VoiceSetup};
    use smallvec::smallvec;

    fn layer(rules: &[(RuleKind, &str, &str)]) -> Arc<CompiledLayer> {
        let rules: Vec<Rule> = rules
            .iter()
            .enumerate()
            .map(|(i, (kind, pattern, replace))| Rule {
                id: u32::try_from(i).unwrap() + 1,
                kind: *kind,
                pattern: (*pattern).to_owned(),
                replace: (*replace).to_owned(),
                case: false,
                lang: None,
            })
            .collect();
        Arc::new(compile_rules(&rules, crate::dict::Limits::default()).unwrap())
    }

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

    fn runtime(dicts: DictSet, scope: DictScope, plan: LangPlan) -> Arc<TextRuntime> {
        runtime_with_symbols(
            dicts,
            SymbolTables::build(&SymbolLayers::default()),
            scope,
            plan,
        )
    }

    fn runtime_with_symbols(
        dicts: DictSet,
        symbols: SymbolTables,
        scope: DictScope,
        plan: LangPlan,
    ) -> Arc<TextRuntime> {
        Arc::new(TextRuntime::new(
            Arc::new(TextSnapshot::new(Arc::new(symbols), Arc::new(dicts))),
            Arc::new(scope),
            plan,
        ))
    }

    fn en_opts(punct: Punct, text: Option<Arc<TextRuntime>>) -> crate::verbalize::VerbalizeOpts {
        crate::verbalize::VerbalizeOpts {
            punct,
            caps: Caps::PITCH,
            lang: SpeechLang::from(Lang::En),
            text,
        }
    }

    fn ru_opts(punct: Punct, text: Option<Arc<TextRuntime>>) -> crate::verbalize::VerbalizeOpts {
        crate::verbalize::VerbalizeOpts {
            lang: SpeechLang::from(Lang::Ru),
            ..en_opts(punct, text)
        }
    }

    #[test]
    fn dictionary_runs_before_symbols() {
        let mut dicts = DictSet::empty();
        dicts.set_shipped("en", layer(&[(RuleKind::Anywhere, "C++", "cpp")]));
        let scope = DictScope::default();
        let rt = runtime(dicts, scope, plan("en", "", false, &[]));
        let v = Verbalizer;
        let o = en_opts(Punct::All, Some(rt));
        assert_eq!(v.unit("C++", How::Word, &o), "cpp");
        // Without a runtime there are no dictionaries, so the symbols are named.
        let bare = en_opts(Punct::All, None);
        assert_eq!(v.unit("C++", How::Word, &bare), "C plus plus");
    }

    #[test]
    fn shipped_d6_always_applies_with_a_runtime_even_when_dictionaries_are_off() {
        let rt = runtime(
            DictSet::default(),
            DictScope::off(),
            plan("en", "", false, &[]),
        );
        let v = Verbalizer;
        let o = en_opts(Punct::None, Some(rt));
        assert_eq!(v.unit("CamelCase", How::Word, &o), "Camel Case");
        assert_eq!(v.unit("version2", How::Word, &o), "version 2");
        // Without a runtime even D6 is absent (PI-1).
        let bare = en_opts(Punct::None, None);
        assert_eq!(v.unit("CamelCase", How::Word, &bare), "CamelCase");
    }

    #[test]
    fn profile_dictionary_precedence_is_most_specific_first() {
        let mut dicts = DictSet::default();
        dicts.set_profile(
            "generic",
            layer(&[(RuleKind::Anywhere, "zorba", "generic-rule")]),
        );
        dicts.set_profile(
            "specific",
            layer(&[(RuleKind::Anywhere, "zorba", "specific-rule")]),
        );
        let p = plan("en", "", false, &[]);
        let v = Verbalizer;

        let specific_first = DictScope {
            profiles: smallvec![Arc::from("specific"), Arc::from("generic")],
            ..DictScope::default()
        };
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                profiles: dicts.profiles.clone(),
                ..DictSet::empty()
            },
            specific_first,
            p.clone(),
        );
        assert_eq!(
            v.unit("zorba", How::Word, &en_opts(Punct::None, Some(rt))),
            "specific-rule",
            "the most specific profile is applied first and consumes the span (DL-2/DL-3)"
        );

        let generic_first = DictScope {
            profiles: smallvec![Arc::from("generic"), Arc::from("specific")],
            ..DictScope::default()
        };
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                profiles: dicts.profiles.clone(),
                ..DictSet::empty()
            },
            generic_first,
            p.clone(),
        );
        assert_eq!(
            v.unit("zorba", How::Word, &en_opts(Punct::None, Some(rt))),
            "generic-rule"
        );

        // D1 (temporary) still outranks every profile.
        let temp = DictScope {
            temp: Some(layer(&[(RuleKind::Anywhere, "zorba", "temp-rule")])),
            profiles: smallvec![Arc::from("specific"), Arc::from("generic")],
            ..DictScope::default()
        };
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                profiles: dicts.profiles.clone(),
                ..DictSet::empty()
            },
            temp,
            p,
        );
        assert_eq!(
            v.unit("zorba", How::Word, &en_opts(Punct::None, Some(rt))),
            "temp-rule"
        );
    }

    #[test]
    fn object_only_input_says_object_for_every_how() {
        let rt = runtime(
            DictSet::empty(),
            DictScope::default(),
            plan("en", "", false, &[]),
        );
        for how in [How::Text, How::Word, How::Line, How::Char] {
            assert_eq!(
                apply_to_text(&rt, "\u{FFFC}", "en", how, Punct::All),
                "object",
                "{how:?}"
            );
            assert_eq!(
                apply_to_text(&rt, "\u{FEFF}\u{FFFC}", "en", how, Punct::All),
                "object",
                "{how:?}"
            );
        }
        // With a runtime the old blank path is gone, and an empty value is still blank.
        assert_eq!(apply_to_text(&rt, "", "en", How::Text, Punct::All), "blank");
        assert_eq!(
            apply_to_text(&rt, "   ", "en", How::Line, Punct::All),
            "blank"
        );
    }

    #[test]
    fn runtime_symbols_follow_the_scope_safe_mode_and_extension_selection() {
        use crate::symbols::SymbolLayer;
        let layers = SymbolLayers::default()
            .with_extension(
                SymbolLayer::new("en", "!\text-bang\tall\tnever\n", "ext-a.dic")
                    .with_extension("ext-a"),
            )
            .with_user(crate::symbols::SymbolLayer::new(
                "en",
                "~\tuser-tilde\tall\tnever\n",
                "user-en.dic",
            ));
        let p = plan("en", "", false, &[]);
        let v = Verbalizer;

        let ext = runtime_with_symbols(
            DictSet::empty(),
            SymbolTables::build(&layers),
            DictScope {
                extensions: smallvec![Arc::from("ext-a")],
                ..DictScope::default()
            },
            p.clone(),
        );
        assert_eq!(
            v.unit("!", How::Char, &en_opts(Punct::All, Some(ext))),
            "ext-bang"
        );

        let safe = runtime_with_symbols(
            DictSet::empty(),
            SymbolTables::build(&layers),
            DictScope::off(),
            p,
        );
        assert_eq!(
            v.unit("!", How::Char, &en_opts(Punct::All, Some(safe.clone()))),
            "bang"
        );
        assert_eq!(
            v.unit("@", How::Char, &en_opts(Punct::All, Some(safe))),
            "at"
        );
    }

    #[test]
    fn d1_to_d6_order_and_chaining() {
        let mut dicts = DictSet::default();
        dicts.set_default(Some(layer(&[(RuleKind::Anywhere, "word", "user")])));
        dicts.set_voice("voice-a", layer(&[(RuleKind::Anywhere, "word", "voice")]));
        dicts.set_profile("p", layer(&[(RuleKind::Anywhere, "word", "profile")]));
        dicts.set_extension("ext", layer(&[(RuleKind::Anywhere, "word", "ext")]));

        let scope = |temp: bool, profiles: bool, extensions: bool| DictScope {
            profiles: if profiles {
                smallvec![Arc::from("p")]
            } else {
                smallvec![]
            },
            extensions: if extensions {
                smallvec![Arc::from("ext")]
            } else {
                smallvec![]
            },
            temp: temp.then(|| layer(&[(RuleKind::Anywhere, "word", "temp")])),
            enabled: true,
            safe_mode: false,
        };
        let p = plan("en", "voice-a", false, &[]);
        let v = Verbalizer;

        // All layers: temp first wins over the same span.
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                voices: dicts.voices.clone(),
                profiles: dicts.profiles.clone(),
                extensions: dicts.extensions.clone(),
                ..DictSet::empty()
            },
            scope(true, true, true),
            p.clone(),
        );
        assert_eq!(
            v.unit("word", How::Word, &en_opts(Punct::None, Some(rt))),
            "temp"
        );

        // Without temp: profile (D2) wins.
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                voices: dicts.voices.clone(),
                profiles: dicts.profiles.clone(),
                extensions: dicts.extensions.clone(),
                ..DictSet::empty()
            },
            scope(false, true, true),
            p.clone(),
        );
        assert_eq!(
            v.unit("word", How::Word, &en_opts(Punct::None, Some(rt))),
            "profile"
        );

        // Without temp/profile: voice (D3) wins over user and extension.
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                voices: dicts.voices.clone(),
                profiles: dicts.profiles.clone(),
                extensions: dicts.extensions.clone(),
                ..DictSet::empty()
            },
            scope(false, false, true),
            p.clone(),
        );
        // plan has default voice voice-a and auto_switch off: effective voice is voice-a.
        assert_eq!(
            v.unit("word", How::Word, &en_opts(Punct::None, Some(rt))),
            "voice"
        );

        // Without voice: user (D4) wins over extension.
        let p_no_voice = plan("en", "", false, &[]);
        let rt = runtime(
            DictSet {
                shipped: dicts.shipped.clone(),
                default: dicts.default.clone(),
                voices: dicts.voices.clone(),
                profiles: dicts.profiles.clone(),
                extensions: dicts.extensions.clone(),
                ..DictSet::empty()
            },
            scope(false, false, true),
            p_no_voice.clone(),
        );
        assert_eq!(
            v.unit("word", How::Word, &en_opts(Punct::None, Some(rt))),
            "user"
        );

        // Without user: extension (D5).
        let mut d = DictSet::default();
        d.set_extension("ext", layer(&[(RuleKind::Anywhere, "word", "ext")]));
        let rt = runtime(d, scope(false, false, true), p_no_voice.clone());
        assert_eq!(
            v.unit("word", How::Word, &en_opts(Punct::None, Some(rt))),
            "ext"
        );

        // Off: D1-D5 are bypassed but D6 still applies.
        let mut d = DictSet::default();
        d.set_default(Some(layer(&[(RuleKind::Anywhere, "word", "user")])));
        let rt = runtime(d, DictScope::off(), p_no_voice.clone());
        assert_eq!(
            v.unit("word CamelCase", How::Word, &en_opts(Punct::None, Some(rt))),
            "word Camel Case"
        );

        // Layers chain: the output of one layer is the input of the next.
        let mut d = DictSet::default();
        d.set_default(Some(layer(&[(RuleKind::Anywhere, "def", "ghi")])));
        let scope = DictScope {
            temp: Some(layer(&[(RuleKind::Anywhere, "abc", "def")])),
            ..DictScope::default()
        };
        let rt = runtime(d, scope, p_no_voice);
        assert_eq!(
            v.unit("abc", How::Word, &en_opts(Punct::None, Some(rt))),
            "ghi"
        );
    }

    #[test]
    fn voice_layer_selects_by_resolved_run_voice_and_recorded_language() {
        let mut dicts = DictSet::default();
        dicts.set_voice("en-us", layer(&[(RuleKind::Word, "world", "earth")]));
        dicts.set_default(Some(layer(&[(RuleKind::Word, "Привет", "Здравствуй")])));
        let p = plan("ru", "ru-voice", true, &[("en", "en-us")]);
        let scope = DictScope::default();
        let rt = runtime(dicts, scope, p);
        let v = Verbalizer;
        let o = ru_opts(Punct::None, Some(rt));
        assert_eq!(v.unit("Привет, world", How::Text, &o), "Здравствуй, earth");
        // A per-language script switch without the voice override uses the default voice.
        let mut dicts = DictSet::default();
        dicts.set_voice("ru-voice", layer(&[(RuleKind::Word, "world", "earth")]));
        let rt = runtime(
            dicts,
            DictScope::default(),
            plan("ru", "ru-voice", true, &[]),
        );
        let o = ru_opts(Punct::None, Some(rt));
        assert_eq!(v.unit("Привет, world", How::Text, &o), "Привет, earth");
    }

    #[test]
    fn per_script_symbol_tables_and_spacing() {
        let rt = runtime(
            DictSet::default(),
            DictScope::default(),
            plan("ru", "", true, &[]),
        );
        let v = Verbalizer;
        let o = ru_opts(Punct::All, Some(rt));
        let said = v.unit("Привет? world?", How::Text, &o);
        assert_eq!(said, "Привет вопросительный знак? world question?");
    }

    #[test]
    fn dr1_char_and_spell_skip_dictionaries() {
        let mut dicts = DictSet::default();
        dicts.set_default(Some(layer(&[
            (RuleKind::Word, "C", "Z"),
            (RuleKind::Word, "ab", "xy"),
        ])));
        let rt = runtime(dicts, DictScope::default(), plan("en", "", false, &[]));
        let v = Verbalizer;
        let o = en_opts(Punct::None, Some(rt.clone()));
        // Character moves and typed/key echo use How::Char: no dictionary.
        assert_eq!(v.unit("C", How::Char, &o), "C");
        // Spelling (letters and phonetic) never passes a dictionary.
        assert_eq!(v.spell("ab", false, &o), "a, b");
        assert_eq!(v.spell("C", false, &o), "C");
        assert_eq!(v.spell("ab", true, &o), "alpha, bravo");
        // Words (including typed-word echo) are transformed.
        assert_eq!(v.unit("ab", How::Word, &o), "xy");
        // Words containing the pattern are transformed too.
        assert_eq!(v.unit("C comes", How::Word, &o), "Z comes");
    }

    #[test]
    fn normalisation_nfc_and_phantoms_run_before_dictionaries() {
        let mut dicts = DictSet::default();
        dicts.set_default(Some(layer(&[
            (RuleKind::Word, "café", "coffee"),
            (RuleKind::Word, "cafe", "diner"),
        ])));
        let rt = runtime(dicts, DictScope::default(), plan("en", "", false, &[]));
        let v = Verbalizer;
        let o = en_opts(Punct::None, Some(rt));
        // Decomposed input is NFC-normalised before matching.
        assert_eq!(v.unit("cafe\u{301}", How::Word, &o), "coffee");
        // Gecko's phantom and embedded-object marks are dropped before matching.
        assert_eq!(v.unit("ca\u{FEFF}fe", How::Word, &o), "diner");
        assert_eq!(v.unit("\u{FFFC}", How::Char, &o), "object");
        assert_eq!(v.unit("  \n", How::Line, &o), "blank");
        assert_eq!(v.unit("", How::Text, &o), "blank");
    }

    #[test]
    fn apply_to_text_matches_unit_and_uses_the_segment_language() {
        let mut dicts = DictSet::default();
        dicts.set_default(Some(layer(&[(RuleKind::Anywhere, "C++", "cpp")])));
        let rt = runtime(dicts, DictScope::default(), plan("ru", "", true, &[]));
        let v = Verbalizer;

        let o = ru_opts(Punct::All, Some(Arc::clone(&rt)));
        assert_eq!(
            apply_to_text(&rt, "C++", "ru", How::Text, Punct::All),
            v.unit("C++", How::Text, &o)
        );
        // Explicit segment language selects its symbols.
        assert_eq!(
            apply_to_text(&rt, "hello?", "en", How::Text, Punct::All),
            "hello question?"
        );
        // Character path names the symbol and never runs dictionaries.
        assert_eq!(
            apply_to_text(&rt, "?", "ru", How::Char, Punct::All),
            "вопросительный знак"
        );
        assert_eq!(apply_to_text(&rt, "", "en", How::Char, Punct::All), "blank");
        assert_eq!(
            apply_to_text(&rt, "\u{FFFC}", "en", How::Char, Punct::All),
            "object"
        );
    }

    #[test]
    fn chain_is_bounded_to_sixteen_layers() {
        let mut dicts = DictSet::default();
        let mut profiles: SmallVec<[ProfileDictId; 8]> = SmallVec::new();
        // temp transforms a; profiles 0..=14 transform b..p (15); profile 15 is the 17th layer.
        let letters = "abcdefghijklmnopq";
        let mut scope = DictScope {
            temp: Some(layer(&[(RuleKind::Word, "a", "A")])),
            ..DictScope::default()
        };
        for (idx, letter) in letters.chars().skip(1).enumerate() {
            let id = format!("p{idx}");
            let upper = letter.to_ascii_uppercase().to_string();
            dicts.set_profile(&id, layer(&[(RuleKind::Word, &letter.to_string(), &upper)]));
            profiles.push(Arc::from(id.as_str()));
        }
        scope.profiles = profiles;
        {
            let (slots, skipped) = dicts.select_layers(&scope, "en", None);
            assert_eq!(slots.len(), 16);
            assert_eq!(skipped.len(), 2);
            assert_eq!(skipped[0], "profile:p15");
            assert_eq!(skipped[1], "shipped:en");
        }
        assert_eq!(dicts.layers_skipped(), 2);

        let rt = runtime(dicts, scope, plan("en", "", false, &[]));
        let v = Verbalizer;
        let o = en_opts(Punct::None, Some(rt));
        let input = letters
            .chars()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            v.unit(&input, How::Word, &o),
            "A B C D E F G H I J K L M N O P q"
        );
    }

    #[test]
    fn chain_output_is_capped_at_sixty_four_kib() {
        let big = "ж".repeat(256);
        let scope = DictScope {
            temp: Some(layer(&[(RuleKind::Anywhere, "a", &big)])),
            ..DictScope::default()
        };
        let rt = runtime(DictSet::default(), scope, plan("en", "", false, &[]));
        let v = Verbalizer;
        let out = v.unit(
            &"a".repeat(40_000),
            How::Word,
            &en_opts(Punct::None, Some(Arc::clone(&rt))),
        );
        assert!(out.len() <= 64 * 1024, "len {}", out.len());
        assert!(out.is_char_boundary(out.len()));
        assert_eq!(rt.snapshot.dicts.chain_output_capped(), 1);
    }

    #[test]
    fn runtime_d6_and_default_tables_without_layers() {
        let empty = runtime(
            DictSet::empty(),
            DictScope::default(),
            plan("en", "", false, &[]),
        );
        let v = Verbalizer;
        assert_eq!(
            v.unit("Hi?", How::Text, &en_opts(Punct::All, Some(empty))),
            "Hi question?"
        );
        let shipped = runtime(
            DictSet::default(),
            DictScope::default(),
            plan("ru", "", false, &[]),
        );
        assert_eq!(
            v.unit("ПриветМир", How::Word, &ru_opts(Punct::None, Some(shipped))),
            "Привет Мир"
        );
    }
}
