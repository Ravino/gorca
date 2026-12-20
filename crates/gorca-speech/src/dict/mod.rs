// SPDX-License-Identifier: GPL-3.0-or-later
//! Pronunciation dictionaries (M13, ADR-0017 section 2.2-2.4): a pure, bounded text engine.
//!
//! Rules are parsed from TOML (`parse_file`), compiled into immutable language-bucketed layers
//! (`compile_rules`) and applied in one deterministic leftmost-longest pass per layer
//! (`apply_layer`). Nothing here does I/O, locks or allocation on the hot path beyond the output
//! string and one folded buffer for case-insensitive literal rules.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use aho_corasick::AhoCorasick;
use regex::Regex;
use smallvec::SmallVec;

mod apply;
mod compile;
mod guard;
mod parse;

pub use apply::apply_layer;
pub use compile::compile_rules;
pub use guard::{ProbeCorpus, check_silence};
pub use parse::{parse_file, parse_profile_dictionary, wildcard_to_regex};

/// Layers in one run's chain (DL-5).
pub const MAX_CHAIN_LAYERS: usize = 16;

/// A rule kind (ADR-0017 section 2.3).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum RuleKind {
    Anywhere,
    Word,
    Prefix,
    Suffix,
    Regex,
}

impl RuleKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "anywhere" => RuleKind::Anywhere,
            "word" => RuleKind::Word,
            "prefix" => RuleKind::Prefix,
            "suffix" => RuleKind::Suffix,
            "regex" => RuleKind::Regex,
            _ => return None,
        })
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            RuleKind::Anywhere => "anywhere",
            RuleKind::Word => "word",
            RuleKind::Prefix => "prefix",
            RuleKind::Suffix => "suffix",
            RuleKind::Regex => "regex",
        }
    }

    /// The DM-2 tie rank: `word > prefix/suffix > anywhere > regex`.
    pub(crate) const fn rank(self) -> u8 {
        match self {
            RuleKind::Word => 4,
            RuleKind::Prefix | RuleKind::Suffix => 3,
            RuleKind::Anywhere => 2,
            RuleKind::Regex => 1,
        }
    }
}

/// One dictionary rule. `lang == None` means `*` (every language).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rule {
    pub id: u32,
    pub kind: RuleKind,
    pub pattern: String,
    pub replace: String,
    pub case: bool,
    pub lang: Option<String>,
}

impl Rule {
    /// The language tag as shown by `gorca dict list`: `*` when the rule applies to all.
    pub fn lang_label(&self) -> &str {
        self.lang.as_deref().unwrap_or("*")
    }
}

/// Bounds from ADR-0017 DF-2 and DM-4/DM-6.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Limits {
    /// User/extension dictionary file size.
    pub max_file_bytes: usize,
    /// Shipped dictionary file size.
    pub max_shipped_file_bytes: usize,
    /// Rules per file.
    pub max_rules: usize,
    pub max_pattern_scalars: usize,
    pub max_pattern_bytes: usize,
    pub max_replace_scalars: usize,
    pub max_replace_bytes: usize,
    pub max_regex_rules: usize,
    pub max_regex_bytes: usize,
    pub max_layer_bytes: usize,
    /// Input beyond this many bytes is copied unchanged (DM-4).
    pub max_input_bytes: usize,
    /// Output limit of the whole D1-D6 chain (DM-4).
    pub max_chain_bytes: usize,
    /// Layers in one run (DL-5).
    pub max_layers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_bytes: 1024 * 1024,
            max_shipped_file_bytes: 256 * 1024,
            max_rules: 8192,
            max_pattern_scalars: 256,
            max_pattern_bytes: 1024,
            max_replace_scalars: 256,
            max_replace_bytes: 1024,
            max_regex_rules: 256,
            max_regex_bytes: 64 * 1024,
            max_layer_bytes: 4 * 1024 * 1024,
            max_input_bytes: 16 * 1024,
            max_chain_bytes: 64 * 1024,
            max_layers: MAX_CHAIN_LAYERS,
        }
    }
}

impl Limits {
    /// Limits for the embedded shipped dictionaries (smaller file cap).
    #[must_use]
    pub fn for_source(&self, shipped: bool) -> Self {
        let mut l = self.clone();
        if shipped {
            l.max_file_bytes = self.max_shipped_file_bytes;
        }
        l
    }
}

/// Where a dictionary file came from; used for the size limit and diagnostic labels.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Source {
    pub file: String,
    pub shipped: bool,
}

impl Source {
    pub fn new(file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            shipped: false,
        }
    }

    pub fn shipped(tag: &str) -> Self {
        Self {
            file: format!("shipped:{tag}"),
            shipped: true,
        }
    }

    pub fn user(path: impl Into<String>) -> Self {
        Self::new(path)
    }

    pub fn voice(id: &str) -> Self {
        Self::new(format!("voice:{id}"))
    }

    pub fn profile(id: &str) -> Self {
        Self::new(format!("profile:{id}"))
    }

    pub fn extension(id: &str, path: &str) -> Self {
        Self::new(format!("{id}/{path}"))
    }

    pub fn temp() -> Self {
        Self::new("temp")
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DiagKind {
    File,
    Schema,
    Syntax,
    Rule,
    Limit,
    Regex,
    Guard,
    Warning,
}

impl DiagKind {
    /// Warnings (unknown `@` rules, duplicate ids) do not make `check` fail.
    pub fn is_error(self) -> bool {
        !matches!(self, DiagKind::Warning)
    }
}

/// One diagnostic; `message` starts with a stable machine code (`schema_unsupported:2`,
/// `dict_silence_guard`, ...) so the CLI can render it and tests can match it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictDiag {
    pub file: String,
    pub line: Option<usize>,
    pub rule: Option<u32>,
    pub kind: DiagKind,
    pub message: String,
}

impl DictDiag {
    pub(crate) fn new(
        file: &str,
        line: Option<usize>,
        rule: Option<u32>,
        kind: DiagKind,
        message: impl Into<String>,
    ) -> Self {
        Self {
            file: file.to_owned(),
            line,
            rule,
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for DictDiag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", self.file)?;
        if let Some(line) = self.line {
            write!(f, "{line}:")?;
        }
        write!(f, "{:?}:{}", self.kind, self.message)
    }
}

impl std::error::Error for DictDiag {}

/// The result of parsing one dictionary file: valid rules plus per-rule and file diagnostics.
#[derive(Clone, Debug, Default)]
pub struct ParsedFile {
    pub rules: Vec<Rule>,
    pub diags: Vec<DictDiag>,
}

impl ParsedFile {
    pub fn has_errors(&self) -> bool {
        self.diags.iter().any(|d| d.kind.is_error())
    }
}

pub(crate) struct CompiledRule {
    pub(crate) id: u32,
    pub(crate) kind: RuleKind,
    pub(crate) replace: String,
}

pub(crate) struct LiteralAc {
    pub(crate) ac: Option<AhoCorasick>,
    /// Rules sharing the pattern with this pattern id.
    pub(crate) groups: Vec<SmallVec<[usize; 1]>>,
}

impl LiteralAc {
    pub(crate) fn empty() -> Self {
        Self {
            ac: None,
            groups: Vec::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ac.is_none()
    }
}

pub(crate) struct RegexEntry {
    pub(crate) rule_idx: usize,
    pub(crate) regex: Regex,
}

pub(crate) struct Bucket {
    pub(crate) exact: LiteralAc,
    pub(crate) folded: LiteralAc,
    pub(crate) regexes: Vec<RegexEntry>,
}

impl Bucket {
    pub(crate) fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.folded.is_empty() && self.regexes.is_empty()
    }
}

/// An immutable compiled layer (`Send + Sync`): AC automata per case mode, bounded regexes and
/// language buckets.
pub struct CompiledLayer {
    pub(crate) rules: Vec<CompiledRule>,
    pub(crate) all: Bucket,
    pub(crate) tags: HashMap<String, Bucket>,
    pub(crate) limits: Limits,
    pub(crate) memory_bytes: usize,
    pub(crate) candidates_capped: AtomicU64,
    pub(crate) output_capped: AtomicU64,
}

impl fmt::Debug for CompiledLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledLayer")
            .field("rules", &self.rules.len())
            .field("tags", &self.tags.len())
            .field("memory_bytes", &self.memory_bytes)
            .finish_non_exhaustive()
    }
}

impl CompiledLayer {
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn rule_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.rules.iter().map(|r| r.id)
    }

    pub fn memory_bytes(&self) -> usize {
        self.memory_bytes
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Candidates dropped because of the DM-6 per-layer candidate budget.
    pub fn candidates_capped(&self) -> u64 {
        self.candidates_capped.load(Ordering::Relaxed)
    }

    /// Outputs truncated because of DM-4 (or the 1 KiB regex expansion bound).
    pub fn output_capped(&self) -> u64 {
        self.output_capped.load(Ordering::Relaxed)
    }

    pub fn reset_counters(&self) {
        self.candidates_capped.store(0, Ordering::Relaxed);
        self.output_capped.store(0, Ordering::Relaxed);
    }
}

/// One layer in the D1-D6 chain of a run.
#[derive(Clone, Copy, Debug)]
pub enum LayerSlot<'a> {
    Temp(&'a CompiledLayer),
    Profile(&'a str, &'a CompiledLayer),
    Voice(&'a str, &'a CompiledLayer),
    Default(&'a CompiledLayer),
    Extension(&'a str, &'a CompiledLayer),
    Shipped(&'a str, &'a CompiledLayer),
}

impl<'a> LayerSlot<'a> {
    pub fn layer(self) -> &'a CompiledLayer {
        match self {
            LayerSlot::Temp(l)
            | LayerSlot::Profile(_, l)
            | LayerSlot::Voice(_, l)
            | LayerSlot::Default(l)
            | LayerSlot::Extension(_, l)
            | LayerSlot::Shipped(_, l) => l,
        }
    }

    pub fn label(self) -> String {
        match self {
            LayerSlot::Temp(_) => "temp".to_owned(),
            LayerSlot::Profile(id, _) => format!("profile:{id}"),
            LayerSlot::Voice(id, _) => format!("voice:{id}"),
            LayerSlot::Default(_) => "default".to_owned(),
            LayerSlot::Extension(id, _) => format!("extension:{id}"),
            LayerSlot::Shipped(tag, _) => format!("shipped:{tag}"),
        }
    }
}

/// The compiled snapshot of all dictionary layers (built by the config task, immutable).
#[derive(Debug)]
pub struct DictSet {
    pub(crate) shipped: HashMap<String, Arc<CompiledLayer>>,
    pub(crate) default: Option<Arc<CompiledLayer>>,
    pub(crate) voices: HashMap<String, Arc<CompiledLayer>>,
    pub(crate) profiles: HashMap<String, Arc<CompiledLayer>>,
    pub(crate) extensions: HashMap<String, Vec<Arc<CompiledLayer>>>,
    pub(crate) chain_output_capped: AtomicU64,
    pub(crate) layers_skipped: AtomicU64,
}

impl Default for DictSet {
    /// The shipped D6 layers only.
    fn default() -> Self {
        let mut set = Self::empty();
        for (tag, text) in crate::dict::shipped_data() {
            if let Ok(layer) = compile::compile_builtin(tag, text) {
                set.shipped.insert(tag.to_owned(), layer);
            }
        }
        set
    }
}

impl DictSet {
    /// An empty set without shipped layers (tests, or a snapshot being assembled).
    pub fn empty() -> Self {
        Self {
            shipped: HashMap::new(),
            default: None,
            voices: HashMap::new(),
            profiles: HashMap::new(),
            extensions: HashMap::new(),
            chain_output_capped: AtomicU64::new(0),
            layers_skipped: AtomicU64::new(0),
        }
    }

    pub fn set_shipped(&mut self, tag: &str, layer: Arc<CompiledLayer>) {
        if let Some(tag) = crate::lang::normalize_tag(tag) {
            self.shipped.insert(tag.to_string(), layer);
        }
    }

    pub fn set_default(&mut self, layer: Option<Arc<CompiledLayer>>) {
        self.default = layer;
    }

    pub fn set_voice(&mut self, voice: &str, layer: Arc<CompiledLayer>) {
        self.voices.insert(voice.to_owned(), layer);
    }

    pub fn set_profile(&mut self, id: &str, layer: Arc<CompiledLayer>) {
        self.profiles.insert(id.to_owned(), layer);
    }

    pub fn set_extension(&mut self, id: &str, layer: Arc<CompiledLayer>) {
        self.extensions.insert(id.to_owned(), vec![layer]);
    }

    pub fn add_extension_layer(&mut self, id: &str, layer: Arc<CompiledLayer>) {
        self.extensions
            .entry(id.to_owned())
            .or_default()
            .push(layer);
    }

    pub fn default_layer(&self) -> Option<&Arc<CompiledLayer>> {
        self.default.as_ref()
    }

    pub fn voice_layer(&self, voice: &str) -> Option<&Arc<CompiledLayer>> {
        self.voices.get(voice)
    }

    pub fn profile_layer(&self, id: &str) -> Option<&Arc<CompiledLayer>> {
        self.profiles.get(id)
    }

    pub fn extension_layers(&self, id: &str) -> &[Arc<CompiledLayer>] {
        self.extensions.get(id).map_or(&[], Vec::as_slice)
    }

    /// The shipped D6 layer for a run tag: the exact tag, then its prefixes, then `en`.
    pub fn shipped_for(&self, tag: &str) -> Option<(&str, &Arc<CompiledLayer>)> {
        let norm = lookup_tag(tag);
        for prefix in tag_prefixes(&norm) {
            if let Some((key, layer)) = self.shipped.get_key_value(prefix) {
                return Some((key.as_str(), layer));
            }
        }
        self.shipped
            .get_key_value("en")
            .map(|(k, v)| (k.as_str(), v))
    }

    /// Build the ordered layer chain for one run: D1 temp, D2 profiles, D3 voice, D4 user,
    /// D5 extensions, D6 shipped. Layers beyond `max_layers` are skipped and named in the second
    /// return value (DL-5).
    pub fn select_layers<'a>(
        &'a self,
        scope: &'a crate::pipeline::DictScope,
        tag: &str,
        voice: Option<&'a str>,
    ) -> (SmallVec<[LayerSlot<'a>; 16]>, SmallVec<[String; 2]>) {
        let mut out: SmallVec<[LayerSlot<'a>; 16]> = SmallVec::new();
        let mut skipped: SmallVec<[String; 2]> = SmallVec::new();
        let norm = lookup_tag(tag);
        let mut push = |slot: LayerSlot<'a>| {
            if out.len() < MAX_CHAIN_LAYERS {
                out.push(slot);
            } else {
                self.layers_skipped.fetch_add(1, Ordering::Relaxed);
                if skipped.len() < 2 {
                    skipped.push(slot.label());
                }
            }
        };
        if scope.enabled {
            if let Some(layer) = scope.temp.as_deref() {
                push(LayerSlot::Temp(layer));
            }
            for id in &scope.profiles {
                if let Some(layer) = self.profiles.get(id.as_ref()) {
                    push(LayerSlot::Profile(id.as_ref(), layer));
                }
            }
            if let Some(voice) = voice
                && !voice.is_empty()
                && let Some(layer) = self.voices.get(voice)
            {
                push(LayerSlot::Voice(voice, layer));
            }
            if let Some(layer) = self.default.as_deref() {
                push(LayerSlot::Default(layer));
            }
            for id in &scope.extensions {
                for layer in self.extension_layers(id.as_ref()) {
                    push(LayerSlot::Extension(id.as_ref(), layer));
                }
            }
        }
        if let Some((matched, layer)) = self.shipped_for(&norm) {
            push(LayerSlot::Shipped(matched, layer));
        }
        (out, skipped)
    }

    pub fn chain_output_capped(&self) -> u64 {
        self.chain_output_capped.load(Ordering::Relaxed)
    }

    pub fn layers_skipped(&self) -> u64 {
        self.layers_skipped.load(Ordering::Relaxed)
    }

    pub fn reset_counters(&self) {
        self.chain_output_capped.store(0, Ordering::Relaxed);
        self.layers_skipped.store(0, Ordering::Relaxed);
    }

    pub(crate) fn note_chain_capped(&self) {
        self.chain_output_capped.fetch_add(1, Ordering::Relaxed);
    }
}

/// Normalise a tag for dictionary lookup without allocating when it is already normal.
pub(crate) fn lookup_tag(tag: &str) -> Cow<'_, str> {
    let trimmed = tag.trim();
    let normalized_shape = !trimmed.is_empty()
        && trimmed.len() <= 35
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !trimmed.starts_with('-')
        && !trimmed.ends_with('-')
        && !trimmed.contains("--");
    if normalized_shape {
        Cow::Borrowed(trimmed)
    } else {
        match crate::lang::normalize_tag(tag) {
            Some(t) => Cow::Owned(t.to_string()),
            None => Cow::Borrowed(""),
        }
    }
}

/// Prefixes of a normalized tag from most to least specific, without allocating: `ru-ru` ->
/// `ru-ru`, `ru`; an empty tag yields no prefixes.
pub(crate) fn tag_prefixes(tag: &str) -> impl Iterator<Item = &str> {
    let mut end = if tag.is_empty() {
        None
    } else {
        Some(tag.len())
    };
    std::iter::from_fn(move || {
        let e = end?;
        let prefix = &tag[..e];
        end = tag[..e].rfind('-');
        Some(prefix)
    })
}

/// The embedded shipped D6 dictionary files.
pub(crate) fn shipped_data() -> [(&'static str, &'static str); 2] {
    [
        ("en", include_str!("../../data/dict/en.toml")),
        ("ru", include_str!("../../data/dict/ru.toml")),
    ]
}
