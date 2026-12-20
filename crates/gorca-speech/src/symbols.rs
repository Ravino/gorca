// SPDX-License-Identifier: GPL-3.0-or-later
//! Symbol tables per language (ADR-0007 VB-1/VB-2, ADR-0017 section 2.5).
//!
//! A table maps a symbol to a spoken name, the lowest punctuation level at which the name is
//! spoken, and a preserve rule (keep the mark in the text so the server still pauses). Tables are
//! built per normalized BCP-47 tag with the fallback chain `[tag, prefixes..., en]`, and each tag
//! overlays the shipped, extension and user layers in that order (SY-2/SY-3).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use smallvec::SmallVec;

const EN_DIC: &str = include_str!("../data/symbols-en.dic");
const RU_DIC: &str = include_str!("../data/symbols-ru.dic");

/// The language with a message catalog (defined by `gorca-i18n`).
pub use gorca_i18n::Lang;

/// A speech language: its normalized BCP-47 tag and the catalog used for UI words. Catalog
/// language is English for tags without a catalog (SY-1).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SpeechLang {
    pub tag: Arc<str>,
    pub catalog: Lang,
}

impl Default for SpeechLang {
    fn default() -> Self {
        Self::from(Lang::En)
    }
}

impl From<Lang> for SpeechLang {
    fn from(lang: Lang) -> Self {
        Self {
            tag: Arc::from(lang.code()),
            catalog: lang,
        }
    }
}

impl SpeechLang {
    /// Normalize a BCP-47 tag; malformed or empty tags fall back to `en`.
    pub fn from_tag(tag: &str) -> Self {
        let norm = crate::lang::normalize_tag(tag).unwrap_or_else(|| Arc::from("en"));
        let catalog = Lang::from_code(&norm);
        Self { tag: norm, catalog }
    }

    /// Like [`Self::from_tag`] but accepts locale-ish codes (`ru_RU.UTF-8`) by reducing them
    /// through `gorca_i18n::Lang` when they are not valid BCP-47 tags.
    pub fn from_code(code: &str) -> Self {
        match crate::lang::normalize_tag(code) {
            Some(_) => Self::from_tag(code),
            None => Self::from(Lang::from_code(code)),
        }
    }

    pub fn code(&self) -> &str {
        &self.tag
    }
}

/// The level at which a symbol is spoken by name. `Char` is spoken only when one character is
/// read; `None` is spoken at every level.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Level {
    None,
    Some,
    Most,
    All,
    Char,
}

impl Level {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "none" => Level::None,
            "some" => Level::Some,
            "most" => Level::Most,
            "all" => Level::All,
            "char" => Level::Char,
            _ => return None,
        })
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Preserve {
    Never,
    Always,
    Norep,
}

#[derive(Clone, Debug)]
pub(crate) struct Sym {
    name: Box<str>,
    level: Level,
    preserve: Preserve,
}

/// The context-dependent rules, as in NVDA's `complexSymbols`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Rule {
    SentenceDot,
    SentenceBang,
    SentenceQuestion,
    PhraseSemi,
    PhraseColon,
    MultipleDot,
    DecimalPoint,
    DecimalComma,
    InwordApostrophe,
    NegativeNumber,
}

const RULES: [(&str, Rule); 10] = [
    ("sentence.dot", Rule::SentenceDot),
    ("sentence.bang", Rule::SentenceBang),
    ("sentence.question", Rule::SentenceQuestion),
    ("phrase.semi", Rule::PhraseSemi),
    ("phrase.colon", Rule::PhraseColon),
    ("multiple.dot", Rule::MultipleDot),
    ("decimal.point", Rule::DecimalPoint),
    ("decimal.comma", Rule::DecimalComma),
    ("inword.apostrophe", Rule::InwordApostrophe),
    ("negative.number", Rule::NegativeNumber),
];

#[derive(Clone, Debug, Default)]
pub struct Table {
    simple: HashMap<char, Sym>,
    /// Multi-character symbols (`...`), longest first.
    multi: Vec<(Box<str>, Sym)>,
    rules: HashMap<usize, Sym>,
    /// The catalog language for the UI words (blank, object, cap, level names).
    catalog: Lang,
}

fn rule_index(r: Rule) -> usize {
    RULES.iter().position(|(_, x)| *x == r).unwrap_or(0)
}

#[derive(Clone, Debug)]
pub(crate) enum SymEntry {
    Simple(char, Sym),
    Multi(Box<str>, Sym),
    Rule(usize, Sym),
}

impl Table {
    fn apply_entry(&mut self, entry: SymEntry) {
        match entry {
            SymEntry::Simple(c, sym) => {
                self.simple.insert(c, sym);
            }
            SymEntry::Multi(key, sym) => {
                self.multi.retain(|(k, _)| *k != key);
                self.multi.push((key, sym));
                self.multi.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
            }
            SymEntry::Rule(idx, sym) => {
                self.rules.insert(idx, sym);
            }
        }
    }

    /// Overlay the lines of `src` onto the table (used by the embedded-table test); returns the
    /// number of diagnostics.
    #[cfg(test)]
    fn overlay(&mut self, src: &str) -> usize {
        let mut diags = Vec::new();
        let (entries, _) = parse_layer(src, "test", &mut diags);
        for entry in entries {
            self.apply_entry(entry);
        }
        diags.len()
    }

    /// The catalog language of the table.
    pub fn lang(&self) -> Lang {
        self.catalog
    }

    pub fn blank(&self) -> &'static str {
        gorca_i18n::t_in(self.catalog, gorca_i18n::MsgId::WordBlank)
    }

    pub fn object(&self) -> &'static str {
        gorca_i18n::t_in(self.catalog, gorca_i18n::MsgId::WordObject)
    }

    pub fn cap(&self) -> &'static str {
        gorca_i18n::t_in(self.catalog, gorca_i18n::MsgId::WordCap)
    }

    /// The spoken name of a punctuation level (rank 0 `none` to 3 `all`).
    pub fn level_name(&self, rank: u8) -> &'static str {
        use gorca_i18n::MsgId as M;
        let id = match rank {
            0 => M::LevelNone,
            1 => M::LevelSome,
            2 => M::LevelMost,
            _ => M::LevelAll,
        };
        gorca_i18n::t_in(self.catalog, id)
    }

    /// What is said when the level changes to `rank`, in full or as the bare level name.
    pub fn level_confirmation(&self, rank: u8, brief: bool) -> String {
        let name = self.level_name(rank);
        if brief {
            name.to_owned()
        } else {
            gorca_i18n::tf_in(
                self.catalog,
                gorca_i18n::MsgId::WordConfirm,
                &[("level", name.into())],
            )
        }
    }

    /// The name of one character, whatever the level (VB-1), or `None` for a plain character.
    pub fn char_name(&self, c: char) -> Option<&str> {
        self.simple
            .get(&c)
            .map(|s| &*s.name)
            .filter(|n| !n.is_empty())
    }

    /// The table of a language (built-in shipped tables and no user/extension layers).
    pub fn of(lang: Lang) -> &'static Table {
        builtin_tables().table_for(lang.code())
    }

    /// Replace the symbols of running text by `rank` (0 none, 1 some, 2 most, 3 all), with
    /// NVDA's rules: marks that end a sentence or phrase keep their pause, a run of four or
    /// more of one symbol is counted, a decimal point and a minus sign before a number are
    /// handled in place, and an apostrophe inside a word is a mark of its own.
    pub fn process(&self, s: &str, rank: u8) -> String {
        let cs: Vec<char> = s.chars().collect();
        let mut out = String::with_capacity(s.len() + 16);
        let mut i = 0;
        while i < cs.len() {
            let c = cs[i];
            // Spaces at the end of the text are dropped.
            if c == ' ' && cs[i..].iter().all(|x| *x == ' ') {
                break;
            }
            if c == '\n' {
                out.push('\n');
                i += 1;
                continue;
            }
            if let Some((rule, len)) = Self::rule_at(&cs, i)
                && let Some(sym) = self.rules.get(&rule_index(rule))
            {
                let text: String = cs[i..i + len].iter().collect();
                emit(&mut out, sym, &text, rank);
                i += len;
                continue;
            }
            if let Some((key, sym)) = self.multi.iter().find(|(k, _)| {
                let n = k.chars().count();
                cs.len() - i >= n && k.chars().zip(&cs[i..]).all(|(a, b)| a == *b)
            }) {
                emit(&mut out, sym, key, rank);
                i += key.chars().count();
                continue;
            }
            if let Some(sym) = self.simple.get(&c) {
                let run = cs[i..].iter().take_while(|x| **x == c).count();
                if run >= 4 {
                    let text: String = cs[i..i + run].iter().collect();
                    if usize::from(rank) >= level_rank(sym.level) && !sym.name.is_empty() {
                        out.push(' ');
                        out.push_str(&run.to_string());
                        out.push(' ');
                        out.push_str(&sym.name);
                        out.push(' ');
                    } else if sym.preserve != Preserve::Never {
                        out.push_str(&text);
                    } else {
                        out.push(' ');
                    }
                    i += run;
                    continue;
                }
                emit(&mut out, sym, c.encode_utf8(&mut [0; 4]), rank);
                i += 1;
                continue;
            }
            out.push(c);
            i += 1;
        }
        collapse(&out)
    }

    fn rule_at(cs: &[char], i: usize) -> Option<(Rule, usize)> {
        let c = cs[i];
        let prev = i.checked_sub(1).map(|p| cs[p]);
        let next = cs.get(i + 1).copied();
        let ends = |n: Option<char>| n.is_none_or(char::is_whitespace);
        let closer = |n: Option<char>| {
            n.is_none_or(|x| {
                x.is_whitespace() || matches!(x, '"' | '\'' | '\u{201d}' | '\u{2019}' | ')')
            })
        };
        let after_text = |p: Option<char>| p.is_some_and(|x| !x.is_whitespace() && x != c);
        match c {
            '.' => {
                if after_text(prev) && closer(next) {
                    return Some((Rule::SentenceDot, 1));
                }
                let run = cs[i..].iter().take_while(|x| **x == '.').count();
                if run >= 4 {
                    return Some((Rule::MultipleDot, run));
                }
                let before_ok = prev.is_none_or(|p| p.is_ascii_digit() || p == ' ' || p == '-');
                if before_ok && next.is_some_and(|n| n.is_ascii_digit()) {
                    return Some((Rule::DecimalPoint, 1));
                }
                None
            }
            '!' if after_text(prev) && closer(next) => Some((Rule::SentenceBang, 1)),
            '?' if after_text(prev) && closer(next) => Some((Rule::SentenceQuestion, 1)),
            ';' if after_text(prev) && ends(next) => Some((Rule::PhraseSemi, 1)),
            ':' if after_text(prev) && ends(next) => Some((Rule::PhraseColon, 1)),
            ',' => {
                let before_ok = prev.is_none_or(|p| p.is_ascii_digit() || p == ' ' || p == '-');
                (before_ok && next.is_some_and(|n| n.is_ascii_digit()))
                    .then_some((Rule::DecimalComma, 1))
            }
            '\'' | '\u{2019}' if prev.is_some_and(char::is_alphanumeric) => {
                Some((Rule::InwordApostrophe, 1))
            }
            '-' | '\u{2212}' => {
                let not_word = !prev.is_some_and(|p| p.is_alphanumeric() || p == '_');
                let mut n = next;
                if n.is_some_and(|x| matches!(x, '$' | '\u{a3}' | '\u{20ac}' | '\u{a5}' | '.')) {
                    n = cs.get(i + 2).copied();
                }
                (not_word && n.is_some_and(|x| x.is_ascii_digit()))
                    .then_some((Rule::NegativeNumber, 1))
            }
            _ => None,
        }
    }
}

fn level_rank(l: Level) -> usize {
    match l {
        Level::None => 0,
        Level::Some => 1,
        Level::Most => 2,
        Level::All => 3,
        Level::Char => 4,
    }
}

/// NVDA's replacement of one match: the name when the level reaches the symbol, and the mark
/// itself kept when the symbol is preserved.
fn emit(out: &mut String, sym: &Sym, text: &str, rank: u8) {
    let reached = usize::from(rank) >= level_rank(sym.level);
    let keep = sym.preserve == Preserve::Always || (sym.preserve == Preserve::Norep && !reached);
    if reached && !sym.name.is_empty() {
        out.push(' ');
        out.push_str(&sym.name);
        out.push_str(if keep { text } else { " " });
    } else if keep {
        out.push_str(text);
    } else {
        out.push(' ');
    }
}

/// Runs of spaces become one, and the ends are trimmed of spaces. A name is separated from
/// the word before it; a kept mark stays attached to the name before it ("comma,").
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == ' ' && (out.is_empty() || out.ends_with(' ') || out.ends_with('\n')) {
            continue;
        }
        out.push(c);
    }
    let n = out.trim_end_matches(' ').len();
    out.truncate(n);
    out
}

/// One symbol table layer: a tag, its tab-format text and a file label for diagnostics.
/// `extension` names the extension that contributes an extension layer (SY-2); it is `None`
/// for shipped and user layers and for unattributed extension layers in direct tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SymbolLayer {
    pub tag: String,
    pub text: String,
    pub file: String,
    pub extension: Option<Arc<str>>,
}

impl SymbolLayer {
    pub fn new(tag: &str, text: impl Into<String>, file: impl Into<String>) -> Self {
        Self {
            tag: tag.to_owned(),
            text: text.into(),
            file: file.into(),
            extension: None,
        }
    }

    /// The extension this layer belongs to (needed for focused-app S2 filtering).
    #[must_use]
    pub fn with_extension(mut self, extension: impl Into<Arc<str>>) -> Self {
        self.extension = Some(extension.into());
        self
    }
}

/// The layers to overlay on the shipped tables: S2 extensions and S3 users (SY-2). `shipped`
/// is reserved for extra shipped layers; the embedded en/ru tables are always included.
#[derive(Clone, Debug, Default)]
pub struct SymbolLayers {
    pub shipped: Vec<SymbolLayer>,
    pub extensions: Vec<SymbolLayer>,
    pub users: Vec<SymbolLayer>,
}

impl SymbolLayers {
    /// The embedded shipped tables as explicit layers (for inspection and tests).
    pub fn shipped_only() -> Self {
        let mut layers = Self::default();
        layers
            .shipped
            .push(SymbolLayer::new("en", EN_DIC, "shipped:en"));
        layers
            .shipped
            .push(SymbolLayer::new("ru", RU_DIC, "shipped:ru"));
        layers
    }

    #[must_use]
    pub fn with_extension(mut self, layer: SymbolLayer) -> Self {
        self.extensions.push(layer);
        self
    }

    #[must_use]
    pub fn with_user(mut self, layer: SymbolLayer) -> Self {
        self.users.push(layer);
        self
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SymDiagKind {
    Syntax,
    UnknownRule,
    IgnoredRule,
    BadTag,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SymbolDiag {
    pub file: String,
    pub line: Option<usize>,
    pub kind: SymDiagKind,
    pub message: String,
}

impl SymbolDiag {
    fn new(file: &str, line: usize, kind: SymDiagKind, message: impl Into<String>) -> Self {
        Self {
            file: file.to_owned(),
            line: Some(line),
            kind,
            message: message.into(),
        }
    }
}

/// All symbol tables built from a set of layers (immutable after build). The parsed source
/// layers are kept so a scoped table (safe mode, or the focused app's extensions) is built
/// without reparsing the files (ADR-0017 SY-2, SY-5).
#[derive(Debug)]
pub struct SymbolTables {
    tables: HashMap<String, Table>,
    diagnostics: Vec<SymbolDiag>,
    unknown_rules: usize,
    sources: Arc<SymbolSources>,
}

impl Default for SymbolTables {
    fn default() -> Self {
        Self::build(&SymbolLayers::default())
    }
}

/// The SY-3 chain from least to most specific: `ru-ru` -> `[en, ru, ru-ru]`.
pub fn fallback_chain(tag: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut cur = tag;
    loop {
        chain.push(cur.to_owned());
        match cur.rfind('-') {
            Some(i) => cur = &cur[..i],
            None => break,
        }
    }
    if !chain.iter().any(|t| t == "en") {
        chain.push("en".to_owned());
    }
    chain.reverse();
    chain
}

type Frag = SmallVec<[SymEntry; 8]>;

/// One layer parsed into its tag's fragment and its own diagnostics.
#[derive(Debug)]
struct ParsedLayer {
    tag: Option<String>,
    frag: Frag,
    diags: Vec<SymbolDiag>,
    unknown: usize,
    extension: Option<Arc<str>>,
}

/// Every parsed layer of a snapshot, by source (lowest to highest).
#[derive(Debug, Default)]
struct SymbolSources {
    shipped: Vec<ParsedLayer>,
    extensions: Vec<ParsedLayer>,
    users: Vec<ParsedLayer>,
}

impl SymbolSources {
    fn from_layers(layers: &SymbolLayers) -> Self {
        let mut sources = Self::default();
        sources.shipped.push(parse_layer_owned(&SymbolLayer::new(
            "en",
            EN_DIC,
            "shipped:en",
        )));
        sources.shipped.push(parse_layer_owned(&SymbolLayer::new(
            "ru",
            RU_DIC,
            "shipped:ru",
        )));
        sources
            .shipped
            .extend(layers.shipped.iter().map(parse_layer_owned));
        sources
            .extensions
            .extend(layers.extensions.iter().map(parse_layer_owned));
        sources
            .users
            .extend(layers.users.iter().map(parse_layer_owned));
        sources
    }
}

struct TagFrags {
    shipped: Vec<Frag>,
    extensions: Vec<Frag>,
    users: Vec<Frag>,
}

impl TagFrags {
    fn new() -> Self {
        Self {
            shipped: Vec::new(),
            extensions: Vec::new(),
            users: Vec::new(),
        }
    }
}

fn parse_layer_owned(layer: &SymbolLayer) -> ParsedLayer {
    let mut diags = Vec::new();
    let Some(norm) = crate::lang::normalize_tag(&layer.tag) else {
        diags.push(SymbolDiag {
            file: layer.file.clone(),
            line: None,
            kind: SymDiagKind::BadTag,
            message: format!("bad_tag:{}", layer.tag),
        });
        return ParsedLayer {
            tag: None,
            frag: Frag::new(),
            diags,
            unknown: 0,
            extension: layer.extension.clone(),
        };
    };
    let file = if layer.file.is_empty() {
        norm.as_ref()
    } else {
        layer.file.as_str()
    };
    let (frag, unknown) = parse_layer(&layer.text, file, &mut diags);
    ParsedLayer {
        tag: Some(norm.to_string()),
        frag,
        diags,
        unknown,
        extension: layer.extension.clone(),
    }
}

fn parse_layer(text: &str, file: &str, diags: &mut Vec<SymbolDiag>) -> (Frag, usize) {
    let mut frag: Frag = SmallVec::new();
    let mut unknown = 0usize;
    for (idx, raw) in text.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "symbols:" || trimmed == "complexSymbols:" {
            continue;
        }
        let mut fields = line.split('\t');
        let Some(key) = fields.next() else {
            diags.push(SymbolDiag::new(
                file,
                line_no,
                SymDiagKind::Syntax,
                "bad_line",
            ));
            continue;
        };
        if let Some(id) = key.strip_prefix('@') {
            if id.starts_with("word.") || id.starts_with("level.") {
                diags.push(SymbolDiag::new(
                    file,
                    line_no,
                    SymDiagKind::IgnoredRule,
                    format!("ignored_rule:{id}"),
                ));
                continue;
            }
            let Some((_, rule)) = RULES.iter().find(|(name, _)| *name == id) else {
                unknown += 1;
                diags.push(SymbolDiag::new(
                    file,
                    line_no,
                    SymDiagKind::UnknownRule,
                    format!("unknown_rule:{id}"),
                ));
                continue;
            };
            let Some(name) = fields.next() else {
                diags.push(SymbolDiag::new(
                    file,
                    line_no,
                    SymDiagKind::Syntax,
                    "bad_rule",
                ));
                continue;
            };
            let Some(sym) = sym_from(name, fields.next(), fields.next()) else {
                diags.push(SymbolDiag::new(
                    file,
                    line_no,
                    SymDiagKind::Syntax,
                    "bad_rule",
                ));
                continue;
            };
            frag.push(SymEntry::Rule(rule_index(*rule), sym));
            continue;
        }
        let Some(name) = fields.next() else {
            diags.push(SymbolDiag::new(
                file,
                line_no,
                SymDiagKind::Syntax,
                "bad_line",
            ));
            continue;
        };
        let Some(sym) = sym_from(name, fields.next(), fields.next()) else {
            diags.push(SymbolDiag::new(
                file,
                line_no,
                SymDiagKind::Syntax,
                "bad_symbol",
            ));
            continue;
        };
        if let Some(hex) = key.strip_prefix("U+") {
            let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) else {
                diags.push(SymbolDiag::new(
                    file,
                    line_no,
                    SymDiagKind::Syntax,
                    "bad_codepoint",
                ));
                continue;
            };
            frag.push(SymEntry::Simple(c, sym));
        } else {
            let mut it = key.chars();
            match (it.next(), it.next()) {
                (Some(c), None) => frag.push(SymEntry::Simple(c, sym)),
                (Some(_), Some(_)) => frag.push(SymEntry::Multi(key.into(), sym)),
                (None, _) => {
                    diags.push(SymbolDiag::new(
                        file,
                        line_no,
                        SymDiagKind::Syntax,
                        "empty_key",
                    ));
                }
            }
        }
    }
    (frag, unknown)
}

fn sym_from(name: &str, level: Option<&str>, preserve: Option<&str>) -> Option<Sym> {
    let level = match level {
        Some(l) => Level::parse(l)?,
        None => Level::All,
    };
    let preserve = match preserve {
        None | Some("never") => Preserve::Never,
        Some("always") => Preserve::Always,
        Some("norep") => Preserve::Norep,
        Some(_) => return None,
    };
    Some(Sym {
        name: name.into(),
        level,
        preserve,
    })
}

/// The shipped-only tables, built once (for paths without a `TextRuntime`).
pub(crate) fn builtin_tables() -> &'static SymbolTables {
    static BUILTIN: OnceLock<SymbolTables> = OnceLock::new();
    BUILTIN.get_or_init(|| SymbolTables::build(&SymbolLayers::default()))
}

fn build_tables(
    sources: &Arc<SymbolSources>,
    extensions: Option<&[Arc<str>]>,
    include_users: bool,
) -> SymbolTables {
    let mut diags: Vec<SymbolDiag> = Vec::new();
    let mut unknown_rules = 0usize;
    let mut by_tag: HashMap<String, TagFrags> = HashMap::new();

    let mut add_layer = |layer: &ParsedLayer, slot: fn(&mut TagFrags) -> &mut Vec<Frag>| {
        diags.extend(layer.diags.iter().cloned());
        unknown_rules += layer.unknown;
        if let Some(tag) = &layer.tag {
            slot(by_tag.entry(tag.clone()).or_insert_with(TagFrags::new)).push(layer.frag.clone());
        }
    };

    for layer in &sources.shipped {
        add_layer(layer, |f| &mut f.shipped);
    }
    match extensions {
        None => {
            for layer in &sources.extensions {
                add_layer(layer, |f| &mut f.extensions);
            }
        }
        Some(ids) => {
            for id in ids {
                for layer in &sources.extensions {
                    if layer.extension.as_deref() == Some(id.as_ref()) {
                        add_layer(layer, |f| &mut f.extensions);
                    }
                }
            }
        }
    }
    if include_users {
        for layer in &sources.users {
            add_layer(layer, |f| &mut f.users);
        }
    }

    let mut tags: Vec<String> = by_tag.keys().cloned().collect();
    if !by_tag.contains_key("en") {
        tags.push("en".to_owned());
    }
    let mut tables = HashMap::with_capacity(tags.len());
    for tag in tags {
        let chain = fallback_chain(&tag);
        let mut table = Table {
            catalog: Lang::from_code(&tag),
            ..Table::default()
        };
        for step in &chain {
            let Some(frags) = by_tag.get(step) else {
                continue;
            };
            for frag in frags
                .shipped
                .iter()
                .chain(frags.extensions.iter())
                .chain(frags.users.iter())
            {
                for entry in frag {
                    table.apply_entry(entry.clone());
                }
            }
        }
        tables.insert(tag, table);
    }
    SymbolTables {
        tables,
        diagnostics: diags,
        unknown_rules,
        sources: Arc::clone(sources),
    }
}

impl SymbolTables {
    /// Build the full tables of every layer (the snapshot's diagnostics and CLI checks).
    pub fn build(layers: &SymbolLayers) -> Self {
        let sources = Arc::new(SymbolSources::from_layers(layers));
        build_tables(&sources, None, true)
    }

    /// Build the tables of one scope (ADR-0017 SY-2, DL-4): safe mode keeps the shipped symbol
    /// tables only; otherwise the user layer and the focused app's matching enabled extension
    /// layers (in `scope.extensions` order) apply over them.
    #[must_use]
    pub fn select(&self, scope: &crate::pipeline::DictScope) -> Self {
        if scope.safe_mode {
            build_tables(&self.sources, Some(&[]), false)
        } else {
            build_tables(&self.sources, Some(&scope.extensions), true)
        }
    }

    /// The effective table for a run tag: its own table when it has layers, otherwise the
    /// longest fallback prefix that does, else English.
    pub fn table_for<'a>(&'a self, tag: &str) -> &'a Table {
        let Some(norm) = crate::lang::normalize_tag(tag) else {
            return self.english();
        };
        let mut cur: &str = &norm;
        loop {
            if let Some(table) = self.tables.get(cur) {
                return table;
            }
            match cur.rfind('-') {
                Some(i) => cur = &cur[..i],
                None => return self.english(),
            }
        }
    }

    fn english(&self) -> &Table {
        static EMPTY: OnceLock<Table> = OnceLock::new();
        self.tables
            .get("en")
            .unwrap_or_else(|| EMPTY.get_or_init(Table::default))
    }

    pub fn diagnostics(&self) -> &[SymbolDiag] {
        &self.diagnostics
    }

    pub fn unknown_rule_count(&self) -> usize {
        self.unknown_rules
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn embedded_tables_parse_without_a_bad_line() {
        let mut t = Table::default();
        assert_eq!(t.overlay(EN_DIC), 0);
        assert_eq!(t.overlay(RU_DIC), 0);
        assert!(t.simple.len() > 80);
        assert_eq!(t.rules.len(), RULES.len());
    }

    #[test]
    fn level_changes_are_confirmed_in_the_language() {
        let en = Table::of(Lang::En);
        assert_eq!(en.level_confirmation(1, false), "punctuation some");
        assert_eq!(en.level_confirmation(1, true), "some");
        let ru = Table::of(Lang::Ru);
        assert_eq!(ru.level_name(0), "нет");
        assert_eq!(ru.level_name(1), "некоторая");
        assert_eq!(ru.level_name(2), "основная");
        assert_eq!(ru.level_name(3), "вся");
        assert_eq!(ru.level_confirmation(2, false), "пунктуация: основная");
        assert_eq!(ru.level_confirmation(0, false), "пунктуация: нет");
    }

    #[test]
    fn language_codes_select_a_table() {
        assert_eq!(Lang::from_code("ru"), Lang::Ru);
        assert_eq!(Lang::from_code("ru_RU.UTF-8"), Lang::Ru);
        assert_eq!(Lang::from_code("ru-RU"), Lang::Ru);
        assert_eq!(Lang::from_code("de"), Lang::En);
        assert_eq!(Lang::from_code(""), Lang::En);
    }

    #[test]
    fn russian_names_come_from_the_russian_table() {
        let ru = Table::of(Lang::Ru);
        assert_eq!(ru.char_name('?'), Some("вопросительный знак"));
        assert_eq!(ru.char_name('₽'), Some("рубль"));
        assert_eq!(ru.char_name('#'), Some("решётка"));
        assert_eq!(Table::of(Lang::En).char_name('#'), Some("number"));
        assert_eq!(Table::of(Lang::En).char_name('@'), Some("at"));
    }

    fn user(tag: &str, text: &str) -> SymbolLayer {
        SymbolLayer::new(tag, text, format!("user-{tag}.dic"))
    }

    #[test]
    fn shipped_tables_build_without_diagnostics() {
        let t = SymbolTables::build(&SymbolLayers::default());
        assert!(t.diagnostics().is_empty(), "{:?}", t.diagnostics());
        assert_eq!(t.unknown_rule_count(), 0);
        assert_eq!(t.table_for("en").char_name('#'), Some("number"));
        assert_eq!(t.table_for("ru").char_name('#'), Some("решётка"));
        assert_eq!(t.table_for("ru-RU").lang(), Lang::Ru);
    }

    #[test]
    fn symbol_layers_are_scoped_by_extension_safe_mode_and_dictionaries_toggle() {
        use crate::pipeline::DictScope;
        let ext_a = SymbolLayer::new(
            "en",
            "!\text-a-bang\tall\tnever\n%\text-a-pct\tall\tnever\n",
            "ext-a.dic",
        )
        .with_extension("ext-a");
        let ext_b = SymbolLayer::new(
            "en",
            "?\text-b-q\tall\tnever\n%\text-b-pct\tall\tnever\n",
            "ext-b.dic",
        )
        .with_extension("ext-b");
        let layers = SymbolLayers::default()
            .with_extension(ext_a)
            .with_extension(ext_b)
            .with_user(user("en", "~\tuser-tilde\tall\tnever\n"));
        let tables = SymbolTables::build(&layers);
        let scope = |ids: &[&str], safe: bool, enabled: bool| DictScope {
            extensions: ids.iter().map(|id| Arc::from(*id)).collect(),
            safe_mode: safe,
            enabled,
            ..DictScope::default()
        };
        let selected =
            |ids: &[&str], safe: bool, enabled: bool| tables.select(&scope(ids, safe, enabled));

        // S2: only the focused app's enabled extensions apply; the user layer still does.
        let a = selected(&["ext-a"], false, true);
        assert_eq!(a.table_for("en").process("!", 3), "ext-a-bang");
        assert_eq!(a.table_for("en").char_name('?'), Some("question"));
        assert_eq!(a.table_for("en").process("~", 3), "user-tilde");

        let b = selected(&["ext-b"], false, true);
        assert_eq!(b.table_for("en").process("?", 3), "ext-b-q");
        assert_eq!(b.table_for("en").char_name('!'), Some("bang"));
        assert_eq!(b.table_for("en").process("~", 3), "user-tilde");

        let none = selected(&[], false, true);
        assert_eq!(none.table_for("en").char_name('!'), Some("bang"));
        assert_eq!(none.table_for("en").char_name('?'), Some("question"));
        assert_eq!(none.table_for("en").process("~", 3), "user-tilde");

        // Extension order follows the scope list (last matching layer wins).
        let both = selected(&["ext-a", "ext-b"], false, true);
        assert_eq!(both.table_for("en").process("%", 3), "ext-b-pct");
        let rev = selected(&["ext-b", "ext-a"], false, true);
        assert_eq!(rev.table_for("en").process("%", 3), "ext-a-pct");

        // Safe mode: shipped symbol tables only, no extension or user overlay.
        let safe = selected(&["ext-a"], true, true);
        assert_eq!(safe.table_for("en").char_name('!'), Some("bang"));
        assert_eq!(safe.table_for("en").char_name('~'), Some("tilde"));

        // `speech.dictionaries = false` is not safe mode (DL-4): user and matching
        // extension symbol layers remain, only dictionaries are off.
        let dicts_off = selected(&["ext-a"], false, false);
        assert_eq!(dicts_off.table_for("en").process("!", 3), "ext-a-bang");
        assert_eq!(dicts_off.table_for("en").process("~", 3), "user-tilde");
    }

    #[test]
    fn extension_and_user_layers_override_shipped_within_a_tag() {
        let layers = SymbolLayers::default()
            .with_extension(SymbolLayer::new("ru", "!\tэкст\tall\tnever\n", "ext.dic"))
            .with_user(user("ru", "!\tюзер\tall\tnever\n"));
        let tables = SymbolTables::build(&layers);
        let ru = tables.table_for("ru");
        assert_eq!(ru.char_name('!'), Some("юзер"));
        assert_eq!(ru.process("!", 3), "юзер");
        // A symbol the higher layers do not mention still comes from the shipped table.
        assert_eq!(ru.char_name('?'), Some("вопросительный знак"));
        // Level and preserve are replaced with the whole rule.
        let layers =
            SymbolLayers::default().with_user(user("en", "@decimal.point\tpoint\tall\tnever\n"));
        let tables = SymbolTables::build(&layers);
        let en = tables.table_for("en");
        assert_eq!(en.process("3.14", 3), "3 point 14");
        assert_eq!(en.process("3.14", 0), "3 14");
    }

    #[test]
    fn fallback_chain_orders_least_to_most_specific() {
        assert_eq!(fallback_chain("ru"), vec!["en", "ru"]);
        assert_eq!(fallback_chain("ru-ru"), vec!["en", "ru", "ru-ru"]);
        assert_eq!(fallback_chain("en-us"), vec!["en", "en-us"]);
        assert_eq!(fallback_chain("en"), vec!["en"]);
        assert_eq!(
            fallback_chain("zh-hans-cn"),
            vec!["en", "zh", "zh-hans", "zh-hans-cn"]
        );

        // A more specific language's shipped table beats a less specific language's user file.
        let mut layers = SymbolLayers::default();
        layers.shipped.push(SymbolLayer::new(
            "ru-ru",
            "!\tшип-руру\tall\tnever\n",
            "shipped:ru-ru",
        ));
        layers.users.push(user("ru", "!\tюзер-ру\tall\tnever\n"));
        let tables = SymbolTables::build(&layers);
        assert_eq!(tables.table_for("ru").char_name('!'), Some("юзер-ру"));
        assert_eq!(tables.table_for("ru-ru").char_name('!'), Some("шип-руру"));
        // Unknown subtag falls back to the nearest ancestor that has layers.
        assert_eq!(
            tables.table_for("ru-ru-alt").char_name('!'),
            Some("шип-руру")
        );
    }

    #[test]
    fn unknown_tags_merge_english_with_their_own_files() {
        let layers = SymbolLayers::default().with_user(user("de", "!\tde-bang\tall\tnever\n"));
        let tables = SymbolTables::build(&layers);
        let de = tables.table_for("de");
        assert_eq!(de.char_name('!'), Some("de-bang"));
        assert_eq!(de.char_name('#'), Some("number"));
        assert_eq!(de.lang(), Lang::En);
        assert_eq!(tables.table_for("de-de").char_name('!'), Some("de-bang"));
        assert_eq!(tables.table_for("xx").char_name('#'), Some("number"));
        assert_eq!(
            tables.table_for("not a tag!").char_name('#'),
            Some("number")
        );
    }

    #[test]
    fn user_ru_ru_layer_sits_on_top_of_ru() {
        let layers = SymbolLayers::default()
            .with_user(user("ru", "?\tвопрос-ру\tall\tnever\n"))
            .with_user(user("ru-ru", "?\tвопрос-руру\tall\tnever\n"));
        let tables = SymbolTables::build(&layers);
        assert_eq!(tables.table_for("ru").char_name('?'), Some("вопрос-ру"));
        assert_eq!(
            tables.table_for("ru-ru").char_name('?'),
            Some("вопрос-руру")
        );
    }

    #[test]
    fn complex_rules_can_be_overridden_and_nvda_rows_are_diagnosed() {
        let text = "\
symbols:
# comment
@sentence.dot\tperiod\tall\talways
@word.blank\tignored
@level.all\tignored
@unknown.rule\tx
U+0021\texclaim\tall\tnever
...\tellipsis3\tall\talways
split-without-tab
bad-preserve\ty\tall\tbogus
ok\tgood\tmost\tnorep
";
        let layers = SymbolLayers::default().with_user(SymbolLayer::new("en", text, "nvda.dic"));
        let tables = SymbolTables::build(&layers);
        let en = tables.table_for("en");
        assert_eq!(en.process("Hi.", 3), "Hi period.");
        assert_eq!(en.char_name('!'), Some("exclaim"));
        assert_eq!(en.process("a...b", 3), "a ellipsis3...b");
        assert_eq!(en.char_name('o'), None);
        assert_eq!(en.process("ok", 2), "good");
        assert_eq!(en.process("ok", 0), "ok");
        assert_eq!(tables.unknown_rule_count(), 1);
        let kinds: Vec<SymDiagKind> = tables.diagnostics().iter().map(|d| d.kind).collect();
        assert!(kinds.contains(&SymDiagKind::IgnoredRule));
        assert!(kinds.contains(&SymDiagKind::UnknownRule));
        assert!(kinds.contains(&SymDiagKind::Syntax));
        // Line numbers are one-based and point at the offending line.
        let ignored = tables
            .diagnostics()
            .iter()
            .find(|d| d.kind == SymDiagKind::IgnoredRule)
            .unwrap();
        assert_eq!(ignored.file, "nvda.dic");
        assert!(ignored.line.unwrap() >= 3);
    }

    #[test]
    fn bad_tag_layers_are_reported_and_skipped() {
        let layers = SymbolLayers::default().with_user(SymbolLayer::new(
            "bad tag!",
            "!\tx\tall\tnever\n",
            "bad.dic",
        ));
        let tables = SymbolTables::build(&layers);
        assert!(
            tables
                .diagnostics()
                .iter()
                .any(|d| d.kind == SymDiagKind::BadTag)
        );
        assert_eq!(tables.table_for("en").char_name('!'), Some("bang"));
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
    }

    // Property test against an independent oracle of SY-2/SY-3.
    #[test]
    fn random_layers_match_the_overlay_oracle() {
        let tags = ["en", "ru", "ru-ru", "en-us", "de", "de-de", "fr-ca"];
        let keys = ['$', '!', '?', '%'];
        let cats = ["en", "ru", "ru-ru", "en-us", "de", "de-de"];
        let mut rng = Lcg(0x0c0f_fee1_1234_5678);
        for case in 0..100 {
            let mut layers = SymbolLayers::default();
            // oracle[(tag, key)] = (name, layer order); order is global layer application order
            // within one tag (shipped, then extensions, then users).
            let mut oracle: HashMap<(String, char), (String, usize)> = HashMap::new();
            for tag in ["en", "ru"] {
                let mut body = String::new();
                for &k in &keys {
                    let _ = writeln!(body, "{k}\tship-{tag}-{}\tall\tnever", k as u32);
                }
                layers
                    .shipped
                    .push(SymbolLayer::new(tag, &body, format!("s-{tag}")));
            }
            let mut order = 0usize;
            for tag in ["en", "ru"] {
                for &k in &keys {
                    oracle.insert(
                        (tag.to_owned(), k),
                        (format!("ship-{tag}-{}", k as u32), order),
                    );
                }
                order += 1;
            }
            for (cat, is_ext) in [("ext", true), ("user", false)] {
                for _ in 0..4 {
                    let idx =
                        usize::try_from(rng.next() % u64::try_from(cats.len()).unwrap()).unwrap();
                    let tag = cats[idx].to_owned();
                    let mut body = String::new();
                    for &k in &keys {
                        if rng.next().is_multiple_of(2) {
                            let name = format!("{cat}-{case}-{order}-{}", k as u32);
                            let _ = writeln!(body, "{k}\t{name}\tall\tnever");
                            oracle.insert((tag.clone(), k), (name, order));
                        }
                    }
                    let layer = SymbolLayer::new(&tag, body, format!("{cat}-{order}"));
                    if is_ext {
                        layers.extensions.push(layer);
                    } else {
                        layers.users.push(layer);
                    }
                    order += 1;
                }
            }
            let tables = SymbolTables::build(&layers);
            for query in tags {
                let chain = fallback_chain(query);
                for &k in &keys {
                    // Higher chain step (more specific tag) wins, then higher layer order.
                    let mut winner: Option<(usize, usize, String)> = None;
                    for (step_pos, step) in chain.iter().enumerate() {
                        if let Some((name, layer_order)) = oracle.get(&(step.clone(), k)) {
                            let cand = (step_pos, *layer_order, name.clone());
                            if winner
                                .as_ref()
                                .is_none_or(|w| (cand.0, cand.1) > (w.0, w.1))
                            {
                                winner = Some(cand);
                            }
                        }
                    }
                    let got = tables.table_for(query).char_name(k);
                    match winner {
                        Some((_, _, name)) => {
                            assert_eq!(got, Some(name.as_str()), "case {case} {query} {k}");
                        }
                        None => assert_eq!(got, None, "case {case} {query} {k}"),
                    }
                }
            }
        }
    }
}
