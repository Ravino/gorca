// SPDX-License-Identifier: GPL-3.0-or-later
//! Braille table registry, policy and override grammar (ADR-0009 sections 5.1 and 9).

use std::collections::BTreeMap;
use std::ops::Range;

use smallvec::SmallVec;

use crate::config::{BrailleConfig, ComputerBraille, EffectiveDots};
use crate::present::{LangTag, StyleHint};

/// Maximum entries accepted in a `braille.table` override.
pub const MAX_OVERRIDE_ENTRIES: usize = 32;
/// Maximum byte length of one table file name.
pub const MAX_TABLE_NAME_LEN: usize = 64;

/// A verified registry row (ADR-0009 section 5.1, platform fact P-8).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TableEntry {
    /// Lower-case primary language subtag.
    pub lang: &'static str,
    /// Literary table.
    pub literary: &'static str,
    /// Computer braille table (8-dot capitals).
    pub computer: &'static str,
    /// Opt-in contracted literary table.
    pub contracted: &'static str,
}

const ENTRIES: [TableEntry; 2] = [
    TableEntry {
        lang: "ru",
        literary: "ru-litbrl.ctb",
        computer: "ru.ctb",
        contracted: "ru-ru-g1.ctb",
    },
    TableEntry {
        lang: "en",
        literary: "en-us-g1.ctb",
        computer: "en-us-comp8.ctb",
        contracted: "en-us-g2.ctb",
    },
];

/// Known contracted literary table names (registry entries and verified Debian 3.33 extras).
const KNOWN_CONTRACTED: &[&str] = &[
    "ru-ru-g1.ctb",
    "en-us-g2.ctb",
    "en-ueb-g2.ctb",
    "en-GB-g2.ctb",
];

/// Verified table registry keyed by primary language subtag.
#[derive(Copy, Clone, Debug)]
pub struct TableRegistry {
    entries: &'static [TableEntry],
}

/// The built-in verified registry.
pub static REGISTRY: TableRegistry = TableRegistry { entries: &ENTRIES };

impl Default for TableRegistry {
    fn default() -> Self {
        REGISTRY
    }
}

impl TableRegistry {
    /// The built-in registry.
    #[must_use]
    pub const fn builtin() -> &'static TableRegistry {
        &REGISTRY
    }

    /// All entries.
    #[must_use]
    pub fn entries(&self) -> &'static [TableEntry] {
        self.entries
    }

    /// Look up a row by lower-case primary language subtag.
    #[must_use]
    pub fn find(&self, primary: &str) -> Option<&'static TableEntry> {
        self.entries.iter().find(|e| e.lang == primary)
    }
}

/// True when a table name is a known contracted literary table.
#[must_use]
pub fn is_contracted_table(table: &str) -> bool {
    KNOWN_CONTRACTED.contains(&table)
}

/// True when a table name matches the override grammar (ADR-0009 section 5.1): non-empty, at
/// most 64 bytes, ASCII letters, digits, `.`, `_` or `-` only, and no `..`.
#[must_use]
pub fn validate_table_name(table: &str) -> bool {
    !table.is_empty()
        && table.len() <= MAX_TABLE_NAME_LEN
        && !table.contains("..")
        && table
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Parsed `braille.table` setting: `"auto"` or a map of language tag to literary table.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TableOverride {
    entries: BTreeMap<String, String>,
}

impl TableOverride {
    /// An `"auto"` override (no entries).
    #[must_use]
    pub fn auto() -> TableOverride {
        TableOverride::default()
    }

    /// True when no override entry is set.
    #[must_use]
    pub fn is_auto(&self) -> bool {
        self.entries.is_empty()
    }

    /// The override entries keyed by normalised language tag.
    #[must_use]
    pub fn entries(&self) -> &BTreeMap<String, String> {
        &self.entries
    }

    /// Parse the `braille.table` grammar for `ui_lang`, collecting syntax diagnostics.
    ///
    /// Malformed entries are ignored; valid entries stay. `"auto"` (or empty) clears the map.
    /// A bare table name is shorthand for `ui_lang=<table>`.
    #[must_use]
    pub fn parse(input: &str, ui_lang: &LangTag) -> (TableOverride, SmallVec<[OverrideIssue; 4]>) {
        let trimmed = input.trim();
        let mut out = TableOverride::default();
        let mut issues = SmallVec::new();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return (out, issues);
        }
        for raw in trimmed.split(',') {
            let entry = raw.trim();
            if entry.is_empty() {
                issues.push(OverrideIssue::Empty);
                continue;
            }
            if let Some((lang, table)) = entry.split_once('=') {
                let lang = lang.trim();
                let table = table.trim();
                let Some(normalised) = LangTag::parse(lang) else {
                    issues.push(OverrideIssue::BadLang {
                        lang: lang.to_owned(),
                    });
                    continue;
                };
                if !validate_table_name(table) {
                    issues.push(OverrideIssue::BadTable {
                        table: table.to_owned(),
                    });
                    continue;
                }
                if !out.put(normalised.as_str(), table) {
                    issues.push(OverrideIssue::TooMany);
                }
            } else {
                if !validate_table_name(entry) {
                    issues.push(OverrideIssue::BadTable {
                        table: entry.to_owned(),
                    });
                    continue;
                }
                if !out.put(ui_lang.as_str(), entry) {
                    issues.push(OverrideIssue::TooMany);
                }
            }
        }
        (out, issues)
    }

    /// Insert one validated entry; returns false when the entry limit is reached.
    pub fn put(&mut self, lang: &str, table: &str) -> bool {
        if !self.entries.contains_key(lang) && self.entries.len() >= MAX_OVERRIDE_ENTRIES {
            return false;
        }
        self.entries.insert(lang.to_owned(), table.to_owned());
        true
    }

    /// Look up an override: exact tag first, then its primary subtag.
    #[must_use]
    pub fn lookup(&self, tag: &LangTag) -> Option<&str> {
        if let Some(table) = self.entries.get(tag.as_str()) {
            return Some(table.as_str());
        }
        self.entries.get(tag.primary()).map(String::as_str)
    }
}

/// A syntax diagnostic from the override grammar.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OverrideIssue {
    /// Empty element between commas.
    #[error("empty braille table override entry")]
    Empty,
    /// Invalid language tag in `lang=table`.
    #[error("invalid language tag in table override: {lang:?}")]
    BadLang {
        /// Rejected language tag.
        lang: String,
    },
    /// Invalid table file name.
    #[error("invalid braille table name: {table:?}")]
    BadTable {
        /// Rejected table name.
        table: String,
    },
    /// Too many entries.
    #[error("too many braille table override entries")]
    TooMany,
}

/// Braille table kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BrailleKind {
    /// Literary braille (may be contracted).
    Literary,
    /// Computer braille (8-dot capitals).
    Computer,
}

impl BrailleKind {
    /// Stable wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            BrailleKind::Literary => 0,
            BrailleKind::Computer => 1,
        }
    }

    /// Decode a wire code.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<BrailleKind> {
        match code {
            0 => Some(BrailleKind::Literary),
            1 => Some(BrailleKind::Computer),
            _ => None,
        }
    }
}

/// What kind of content a region holds, used by the `StyleHint::Auto` policy.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SourceKind {
    /// Terminal screen content.
    Terminal,
    /// Editable text / caret line.
    EditableText,
    /// Code-like field.
    Code,
    /// Prose content.
    Prose,
    /// UI words (catalog messages, roles, states).
    Ui,
    /// Browse-mode document line.
    Browse,
    /// List item.
    List,
    /// Menu item.
    Menu,
    /// Review prose line.
    Review,
    /// Object presentation.
    Object,
}

impl SourceKind {
    /// Whether `computer_braille = "auto"` prefers a computer table for this source.
    #[must_use]
    pub const fn prefers_computer(self) -> bool {
        matches!(
            self,
            SourceKind::Terminal | SourceKind::EditableText | SourceKind::Code
        )
    }
}

/// Effective dots in a table policy (`DotsMode` in ADR-0009 section 5.1).
pub type DotsMode = EffectiveDots;

/// The resolved table choice for one region.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableChoice {
    /// Table file name.
    pub table: String,
    /// Language row that supplied the table.
    pub lang: LangTag,
    /// Effective kind after the 6-dot fallback.
    pub kind: BrailleKind,
    /// True when the table is a known contracted literary table (`compbrlAtCursor` applies).
    pub contracted: bool,
    /// True when a computer request fell back to literary on an effective 6-dot display.
    pub dots_fallback: bool,
}

/// Per-language table policy (ADR-0009 sections 3.1 and 5.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TablePolicy {
    /// UI language fallback.
    pub ui_lang: LangTag,
    /// Literary table overrides keyed by language tag.
    pub overrides: BTreeMap<String, String>,
    /// Computer braille mode.
    pub computer: ComputerBraille,
    /// Effective dots of the display.
    pub dots: DotsMode,
}

impl TablePolicy {
    /// Build a policy from a configuration and a Ready display's reported cell size.
    #[must_use]
    pub fn from_config(config: &BrailleConfig, device_cell_dots: u8) -> TablePolicy {
        TablePolicy {
            ui_lang: config.ui_lang.clone(),
            overrides: config.table.entries().clone(),
            computer: config.computer_braille,
            dots: config.effective_dots(device_cell_dots),
        }
    }

    /// Resolve the table for one region.
    #[must_use]
    pub fn resolve(&self, lang: &LangTag, style: StyleHint, source: SourceKind) -> TableChoice {
        let want_computer = match (self.computer, style) {
            (ComputerBraille::Always, _) | (ComputerBraille::Auto, StyleHint::Computer) => true,
            (ComputerBraille::Never, _) | (ComputerBraille::Auto, StyleHint::Literary) => false,
            (ComputerBraille::Auto, StyleHint::Auto) => source.prefers_computer(),
        };
        let registry = TableRegistry::builtin();
        let (entry, effective_lang) = if let Some(entry) = registry.find(lang.primary()) {
            (entry, lang.clone())
        } else if let Some(entry) = registry.find(self.ui_lang.primary()) {
            (entry, self.ui_lang.clone())
        } else {
            // The registry always carries `en`.
            let entry = registry.find("en").unwrap_or(&ENTRIES[1]);
            (entry, LangTag::from_tag("en"))
        };
        let override_table = |ov: &BTreeMap<String, String>| -> Option<String> {
            let primary = lang.primary();
            if let Some(table) = ov.get(lang.as_str()) {
                return Some(table.clone());
            }
            if let Some(table) = ov.get(primary) {
                return Some(table.clone());
            }
            if let Some(table) = ov.get(effective_lang.as_str()) {
                return Some(table.clone());
            }
            ov.get(effective_lang.primary()).cloned()
        };
        if want_computer {
            if self.dots.is_six() {
                let table =
                    override_table(&self.overrides).unwrap_or_else(|| entry.literary.to_owned());
                let contracted = is_contracted_table(&table);
                TableChoice {
                    table,
                    lang: effective_lang,
                    kind: BrailleKind::Literary,
                    contracted,
                    dots_fallback: true,
                }
            } else {
                TableChoice {
                    table: entry.computer.to_owned(),
                    lang: effective_lang,
                    kind: BrailleKind::Computer,
                    contracted: false,
                    dots_fallback: false,
                }
            }
        } else {
            let table =
                override_table(&self.overrides).unwrap_or_else(|| entry.literary.to_owned());
            let contracted = is_contracted_table(&table);
            TableChoice {
                table,
                lang: effective_lang,
                kind: BrailleKind::Literary,
                contracted,
                dots_fallback: false,
            }
        }
    }
}

/// Split a region text into bounded translation chunks at whitespace boundaries (ADR-0009
/// section 5.2). Returns scalar ranges covering the whole text and the number of long words
/// that had to be split at the scalar cap.
#[must_use]
pub fn plan_chunks(text: &str, max_scalars: usize) -> (SmallVec<[Range<u32>; 2]>, u32) {
    let max = max_scalars.max(1);
    let scalars: Vec<char> = text.chars().collect();
    let mut chunks = SmallVec::new();
    let mut long_word_splits = 0_u32;
    let mut start = 0_usize;
    while start < scalars.len() {
        let remaining = scalars.len() - start;
        if remaining <= max {
            chunks.push(
                u32::try_from(start).unwrap_or(u32::MAX)
                    ..u32::try_from(scalars.len()).unwrap_or(u32::MAX),
            );
            break;
        }
        let limit = start + max;
        // Prefer the last whitespace boundary at or before the limit, after at least one scalar.
        let mut split = None;
        let mut idx = limit;
        while idx > start + 1 {
            idx -= 1;
            if scalars[idx].is_whitespace() {
                split = Some(idx + 1);
                break;
            }
        }
        let end = if let Some(end) = split {
            end
        } else {
            long_word_splits = long_word_splits.saturating_add(1);
            limit
        };
        chunks
            .push(u32::try_from(start).unwrap_or(u32::MAX)..u32::try_from(end).unwrap_or(u32::MAX));
        start = end;
    }
    (chunks, long_word_splits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DotsPolicy;

    fn tag(s: &str) -> LangTag {
        LangTag::from_tag(s)
    }

    fn policy(ui: &str, computer: ComputerBraille, dots: DotsPolicy) -> TablePolicy {
        let mut cfg = BrailleConfig {
            ui_lang: tag(ui),
            computer_braille: computer,
            dots,
            ..BrailleConfig::default()
        };
        cfg.sanitize();
        TablePolicy::from_config(&cfg, if dots == DotsPolicy::Six { 6 } else { 8 })
    }

    #[test]
    fn registry_matches_verified_tables() {
        let reg = TableRegistry::builtin();
        let ru = reg.find("ru").unwrap();
        assert_eq!(ru.literary, "ru-litbrl.ctb");
        assert_eq!(ru.computer, "ru.ctb");
        assert_eq!(ru.contracted, "ru-ru-g1.ctb");
        let en = reg.find("en").unwrap();
        assert_eq!(en.literary, "en-us-g1.ctb");
        assert_eq!(en.computer, "en-us-comp8.ctb");
        assert_eq!(en.contracted, "en-us-g2.ctb");
        assert!(reg.find("de").is_none());
        assert!(reg.find("RU").is_none());
        assert_eq!(reg.entries().len(), 2);
        assert!(is_contracted_table("en-us-g2.ctb"));
        assert!(is_contracted_table("en-GB-g2.ctb"));
        assert!(!is_contracted_table("en-gb-g2.ctb"));
        assert!(!is_contracted_table("ru-tekst.ctb"));
    }

    #[test]
    fn policy_matrix_language_style_source_dots() {
        let p = policy("en", ComputerBraille::Auto, DotsPolicy::Eight);
        assert_eq!(
            p.resolve(&tag("ru"), StyleHint::Auto, SourceKind::Prose)
                .table,
            "ru-litbrl.ctb"
        );
        assert_eq!(
            p.resolve(&tag("ru"), StyleHint::Auto, SourceKind::Terminal)
                .table,
            "ru.ctb"
        );
        assert_eq!(
            p.resolve(&tag("en"), StyleHint::Auto, SourceKind::EditableText)
                .table,
            "en-us-comp8.ctb"
        );
        assert_eq!(
            p.resolve(&tag("en"), StyleHint::Auto, SourceKind::Code)
                .table,
            "en-us-comp8.ctb"
        );
        assert_eq!(
            p.resolve(&tag("en"), StyleHint::Auto, SourceKind::Browse)
                .table,
            "en-us-g1.ctb"
        );
        assert_eq!(
            p.resolve(&tag("en"), StyleHint::Literary, SourceKind::Terminal)
                .table,
            "en-us-g1.ctb"
        );
        assert_eq!(
            p.resolve(&tag("en"), StyleHint::Computer, SourceKind::Prose)
                .table,
            "en-us-comp8.ctb"
        );
        // Unknown language falls back to the UI language entry, then en.
        let ui_ru = policy("ru", ComputerBraille::Auto, DotsPolicy::Eight);
        let choice = ui_ru.resolve(&tag("fr"), StyleHint::Auto, SourceKind::Prose);
        assert_eq!(choice.table, "ru-litbrl.ctb");
        assert_eq!(choice.lang.as_str(), "ru");
        let ui_de = policy("de", ComputerBraille::Auto, DotsPolicy::Eight);
        let choice = ui_de.resolve(&tag("fr"), StyleHint::Auto, SourceKind::Prose);
        assert_eq!(choice.table, "en-us-g1.ctb");
        assert_eq!(choice.lang.as_str(), "en");
        // Region language tag with a region subtag uses the primary entry.
        let choice = p.resolve(&tag("ru-RU"), StyleHint::Auto, SourceKind::Prose);
        assert_eq!(choice.table, "ru-litbrl.ctb");
    }

    #[test]
    fn computer_braille_modes() {
        let always = policy("en", ComputerBraille::Always, DotsPolicy::Eight);
        assert_eq!(
            always
                .resolve(&tag("en"), StyleHint::Auto, SourceKind::Prose)
                .table,
            "en-us-comp8.ctb"
        );
        let never = policy("en", ComputerBraille::Never, DotsPolicy::Eight);
        assert_eq!(
            never
                .resolve(&tag("en"), StyleHint::Auto, SourceKind::Terminal)
                .table,
            "en-us-g1.ctb"
        );
        // "never" forces Literary everywhere, including explicit Computer hints (ADR-0009 5.1).
        let choice = never.resolve(&tag("en"), StyleHint::Computer, SourceKind::Prose);
        assert_eq!(choice.table, "en-us-g1.ctb");
        assert_eq!(choice.kind, BrailleKind::Literary);
        assert!(!choice.contracted);
        // "always" forces Computer except on the six-dot fallback.
        let always = policy("en", ComputerBraille::Always, DotsPolicy::Eight);
        assert_eq!(
            always
                .resolve(&tag("en"), StyleHint::Literary, SourceKind::Prose)
                .table,
            "en-us-comp8.ctb"
        );
    }

    #[test]
    fn six_dot_falls_back_computer_to_literary() {
        let p = policy("ru", ComputerBraille::Auto, DotsPolicy::Six);
        let choice = p.resolve(&tag("ru"), StyleHint::Auto, SourceKind::Terminal);
        assert_eq!(choice.table, "ru-litbrl.ctb");
        assert_eq!(choice.kind, BrailleKind::Literary);
        assert!(choice.dots_fallback);
        assert!(!choice.contracted);
        let en = policy("en", ComputerBraille::Auto, DotsPolicy::Six);
        let choice = en.resolve(&tag("en"), StyleHint::Computer, SourceKind::Prose);
        assert_eq!(choice.table, "en-us-g1.ctb");
        assert!(choice.dots_fallback);
        // Auto with no requirement stays literary without a fallback flag.
        let choice = en.resolve(&tag("en"), StyleHint::Auto, SourceKind::Prose);
        assert_eq!(choice.table, "en-us-g1.ctb");
        assert!(!choice.dots_fallback);
    }

    #[test]
    fn override_grammar_parse_and_validation() {
        let ui = tag("en");
        let (ov, issues) = TableOverride::parse("auto", &ui);
        assert!(ov.is_auto());
        assert!(issues.is_empty());

        let (ov, issues) = TableOverride::parse("en-us-g2.ctb", &ui);
        assert!(issues.is_empty());
        assert_eq!(
            ov.entries().get("en").map(String::as_str),
            Some("en-us-g2.ctb")
        );

        let (ov, issues) = TableOverride::parse("ru=ru-litbrl.ctb, en=en-us-g2.ctb", &ui);
        assert!(issues.is_empty());
        assert_eq!(ov.lookup(&tag("ru")), Some("ru-litbrl.ctb"));
        assert_eq!(ov.lookup(&tag("en")), Some("en-us-g2.ctb"));

        // Malformed entries are diagnosed and ignored; valid siblings stay.
        let (ov, issues) = TableOverride::parse(
            "ru=../bad, en=en-us-g2.ctb, =foo, fr=bad/table, de=de-lit, xx=, =",
            &ui,
        );
        assert_eq!(ov.lookup(&tag("en")), Some("en-us-g2.ctb"));
        assert_eq!(ov.lookup(&tag("de")), Some("de-lit"));
        assert!(ov.lookup(&tag("ru")).is_none());
        assert_eq!(ov.entries().len(), 2);
        assert!(issues.len() >= 5);
        assert!(matches!(issues[0], OverrideIssue::BadTable { .. }));
    }

    #[test]
    fn override_name_validation() {
        assert!(validate_table_name("en-us-g2.ctb"));
        assert!(validate_table_name("ru.ctb"));
        assert!(validate_table_name("a_b-c.ctb"));
        assert!(!validate_table_name(""));
        assert!(!validate_table_name("bad/table"));
        assert!(!validate_table_name("bad\\table"));
        assert!(!validate_table_name(".."));
        assert!(!validate_table_name("ru ctb"));
        assert!(!validate_table_name(&"x".repeat(65)));
        assert!(validate_table_name(&"x".repeat(64)));
    }

    #[test]
    fn override_applies_to_literary_only_and_language_lookup() {
        let ui = tag("ru");
        let (ov, issues) = TableOverride::parse("en=en-us-g2.ctb", &ui);
        assert!(issues.is_empty());
        let mut cfg = BrailleConfig {
            ui_lang: ui.clone(),
            table: ov,
            ..BrailleConfig::default()
        };
        cfg.sanitize();
        let p = TablePolicy::from_config(&cfg, 8);
        let literary = p.resolve(&tag("en-us"), StyleHint::Literary, SourceKind::Prose);
        assert_eq!(literary.table, "en-us-g2.ctb");
        assert!(literary.contracted);
        // Computer table ignores the literary override.
        let computer = p.resolve(&tag("en"), StyleHint::Computer, SourceKind::Prose);
        assert_eq!(computer.table, "en-us-comp8.ctb");
        assert!(!computer.contracted);
        // ru uses the registry default.
        assert_eq!(
            p.resolve(&tag("ru"), StyleHint::Literary, SourceKind::Prose)
                .table,
            "ru-litbrl.ctb"
        );
    }

    #[test]
    fn override_limit_and_put() {
        let mut ov = TableOverride::auto();
        for i in 0..MAX_OVERRIDE_ENTRIES {
            assert!(ov.put(&format!("l{i}"), "x.ctb"));
        }
        assert!(!ov.put("overflow", "x.ctb"));
        assert!(ov.put("l0", "other.ctb"));
    }

    #[test]
    fn plan_chunks_splits_at_whitespace_and_long_words() {
        let (chunks, splits) = plan_chunks("abc", 10);
        assert_eq!(splits, 0);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0], 0..3);

        let (chunks, splits) = plan_chunks("hello world again", 8);
        assert_eq!(splits, 0);
        assert_eq!(chunks.as_slice(), &[0..6, 6..12, 12..17]);

        let (chunks, splits) = plan_chunks("abcdefghij", 4);
        assert_eq!(splits, 2);
        assert_eq!(chunks.as_slice(), &[0..4, 4..8, 8..10]);

        let (chunks, splits) = plan_chunks("", 4);
        assert_eq!(splits, 0);
        assert!(chunks.is_empty());

        let (chunks, splits) = plan_chunks("Привет мир", 8);
        assert_eq!(splits, 0);
        assert_eq!(chunks.as_slice(), &[0..7, 7..10]);
    }
}
