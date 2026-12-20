// SPDX-License-Identifier: GPL-3.0-or-later
//! TOML dictionary parser (ADR-0017 section 2.3). Every bad rule is skipped with a diagnostic;
//! a file-level failure (size, schema, invalid TOML, too many rules) skips the file whole.

use std::collections::BTreeSet;

use toml_edit::{Document, Item, Table};

use super::compile::{build_regex, check_text_fields};
use super::{DiagKind, DictDiag, Limits, ParsedFile, Rule, RuleKind, Source};

const RULE_FIELDS: [&str; 6] = ["id", "match", "pattern", "replace", "case", "lang"];

struct IdAlloc {
    used: BTreeSet<u32>,
    next: u32,
}

impl IdAlloc {
    fn new() -> Self {
        Self {
            used: BTreeSet::new(),
            next: 1,
        }
    }

    fn alloc(&mut self) -> u32 {
        loop {
            let id = self.next;
            self.next = self.next.wrapping_add(1);
            if id != 0 && self.used.insert(id) {
                return id;
            }
            if self.next == 0 {
                self.next = 1;
            }
        }
    }

    fn take(&mut self, id: u32) -> Option<u32> {
        if self.used.insert(id) {
            if id >= self.next {
                self.next = id.saturating_add(1);
            }
            Some(id)
        } else {
            None
        }
    }
}

fn line_of(text: &str, offset: usize) -> usize {
    let mut end = offset.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].matches('\n').count() + 1
}

fn table_line(text: &str, table: &Table) -> Option<usize> {
    table.span().map(|r| line_of(text, r.start))
}

fn item_line(text: &str, item: &Item) -> Option<usize> {
    item.span().map(|r| line_of(text, r.start))
}

fn diag(
    source: &Source,
    line: Option<usize>,
    rule: Option<u32>,
    kind: DiagKind,
    message: impl Into<String>,
) -> DictDiag {
    DictDiag::new(&source.file, line, rule, kind, message.into())
}

fn file_error(
    source: &Source,
    line: Option<usize>,
    kind: DiagKind,
    message: impl Into<String>,
) -> ParsedFile {
    ParsedFile {
        rules: Vec::new(),
        diags: vec![diag(source, line, None, kind, message)],
    }
}

fn parse_toml<'a>(text: &'a str, source: &Source) -> Result<Document<&'a str>, ParsedFile> {
    Document::parse(text).map_err(|err| {
        let line = err.span().map(|r| line_of(text, r.start));
        file_error(source, line, DiagKind::Syntax, format!("toml:{err}"))
    })
}

/// Parse a standalone dictionary file (schema 1, `[[rule]]` or `[[dictionary]]` arrays).
#[allow(clippy::needless_pass_by_value)] // frozen API (ADR-0017 section 2.6) takes Source by value
pub fn parse_file(text: &str, source: Source) -> ParsedFile {
    let limits = Limits::default().for_source(source.shipped);
    if text.len() > limits.max_file_bytes {
        return file_error(
            &source,
            None,
            DiagKind::Limit,
            format!("file_too_large:{}", limits.max_file_bytes),
        );
    }
    let doc = match parse_toml(text, &source) {
        Ok(doc) => doc,
        Err(parsed) => return parsed,
    };
    let root = doc.as_table();
    if let Some(item) = root.get("schema") {
        let Some(version) = item.as_integer() else {
            return file_error(
                &source,
                item_line(text, item),
                DiagKind::Schema,
                "schema_type",
            );
        };
        if version != 1 {
            return file_error(
                &source,
                item_line(text, item),
                DiagKind::Schema,
                format!("schema_unsupported:{version}"),
            );
        }
    }
    let mut diags = Vec::new();
    let default_lang = match root.get("lang") {
        None => None,
        Some(item) => {
            let line = item_line(text, item);
            let Some(tag) = item.as_str() else {
                diags.push(diag(&source, line, None, DiagKind::Rule, "wrong_type:lang"));
                return parse_arrays(
                    root,
                    text,
                    &source,
                    &["rule", "dictionary"],
                    None,
                    &limits,
                    diags,
                );
            };
            if tag.is_empty() || tag == "*" {
                None
            } else if let Some(norm) = crate::lang::normalize_tag(tag) {
                Some(norm.to_string())
            } else {
                diags.push(diag(
                    &source,
                    line,
                    None,
                    DiagKind::Rule,
                    format!("bad_lang:{tag}"),
                ));
                None
            }
        }
    };
    parse_arrays(
        root,
        text,
        &source,
        &["rule", "dictionary"],
        default_lang.as_deref(),
        &limits,
        diags,
    )
}

/// Parse only a profile file's `[[dictionary]]` (or `[[rule]]`) entries; other top-level keys
/// and the profile schema are ignored (ADR-0016 profile files are schema 3, rules are schema 1).
#[allow(clippy::needless_pass_by_value)] // same frozen API pair as parse_file
pub fn parse_profile_dictionary(text: &str, source: Source) -> ParsedFile {
    let limits = Limits::default();
    if text.len() > limits.max_file_bytes {
        return file_error(
            &source,
            None,
            DiagKind::Limit,
            format!("file_too_large:{}", limits.max_file_bytes),
        );
    }
    let doc = match parse_toml(text, &source) {
        Ok(doc) => doc,
        Err(parsed) => return parsed,
    };
    parse_arrays(
        doc.as_table(),
        text,
        &source,
        &["dictionary", "rule"],
        None,
        &limits,
        Vec::new(),
    )
}

fn parse_arrays(
    root: &Table,
    text: &str,
    source: &Source,
    keys: &[&str],
    default_lang: Option<&str>,
    limits: &Limits,
    mut diags: Vec<DictDiag>,
) -> ParsedFile {
    let mut raw_count = 0usize;
    for key in keys {
        if let Some(item) = root.get(key) {
            if let Some(tables) = item.as_array_of_tables() {
                raw_count += tables.len();
            } else {
                diags.push(diag(
                    source,
                    item_line(text, item),
                    None,
                    DiagKind::File,
                    format!("bad_rule_array:{key}"),
                ));
            }
        }
    }
    if raw_count > limits.max_rules {
        diags.push(diag(
            source,
            None,
            None,
            DiagKind::Limit,
            format!("too_many_rules:{}", limits.max_rules),
        ));
        return ParsedFile {
            rules: Vec::new(),
            diags,
        };
    }
    let mut parser = RuleParser {
        text,
        source,
        limits,
        default_lang: default_lang.map(str::to_owned),
        ids: IdAlloc::new(),
        regex_seen: 0,
        diags,
    };
    let mut rules = Vec::new();
    for key in keys {
        let Some(item) = root.get(key) else { continue };
        let Some(tables) = item.as_array_of_tables() else {
            continue;
        };
        for table in tables {
            if let Some(rule) = parser.parse_table(table) {
                rules.push(rule);
            }
        }
    }
    ParsedFile {
        rules,
        diags: parser.diags,
    }
}

struct RuleParser<'a> {
    text: &'a str,
    source: &'a Source,
    limits: &'a Limits,
    default_lang: Option<String>,
    ids: IdAlloc,
    regex_seen: usize,
    diags: Vec<DictDiag>,
}

impl RuleParser<'_> {
    fn fail(&mut self, line: Option<usize>, rule: Option<u32>, message: impl Into<String>) {
        self.diags
            .push(diag(self.source, line, rule, DiagKind::Rule, message));
    }

    fn string_field<'b>(
        &mut self,
        table: &'b Table,
        key: &str,
        field: &'static str,
        line: Option<usize>,
        id: u32,
    ) -> Option<&'b str> {
        let Some(item) = table.get(key) else {
            self.fail(line, Some(id), format!("missing:{field}"));
            return None;
        };
        let Some(value) = item.as_str() else {
            let at = item_line(self.text, item).or(line);
            self.fail(at, Some(id), format!("wrong_type:{field}"));
            return None;
        };
        Some(value)
    }

    fn parse_id(&mut self, table: &Table, line: Option<usize>) -> Option<u32> {
        let Some(item) = table.get("id") else {
            return Some(self.ids.alloc());
        };
        let at = item_line(self.text, item).or(line);
        let Some(v) = item.as_integer() else {
            self.fail(at, None, "wrong_type:id");
            return None;
        };
        let Ok(raw) = u32::try_from(v) else {
            self.fail(at, None, "bad_id_range");
            return None;
        };
        if let Some(id) = self.ids.take(raw) {
            return Some(id);
        }
        let new = self.ids.alloc();
        self.diags.push(diag(
            self.source,
            at,
            Some(new),
            DiagKind::Warning,
            format!("duplicate_id:{raw}->{new}"),
        ));
        Some(new)
    }

    fn parse_table(&mut self, table: &Table) -> Option<Rule> {
        let line = table_line(self.text, table);
        let id = self.parse_id(table, line)?;

        // Unknown fields are a typo trap; skip the rule with a diagnostic.
        for (key, _) in table {
            if !RULE_FIELDS.contains(&key) {
                self.fail(line, Some(id), format!("unknown_field:{key}"));
                return None;
            }
        }

        let kind_str = self.string_field(table, "match", "match", line, id)?;
        let Some(kind) = RuleKind::parse(kind_str) else {
            let at = table
                .get("match")
                .and_then(|item| item_line(self.text, item))
                .or(line);
            self.fail(at, Some(id), format!("unknown_match:{kind_str}"));
            return None;
        };

        let pattern = self
            .string_field(table, "pattern", "pattern", line, id)?
            .to_owned();
        let replace = self
            .string_field(table, "replace", "replace", line, id)?
            .to_owned();

        let case = match table.get("case") {
            None => false,
            Some(item) => {
                let Some(value) = item.as_bool() else {
                    let at = item_line(self.text, item).or(line);
                    self.fail(at, Some(id), "wrong_type:case");
                    return None;
                };
                value
            }
        };

        let lang = match table.get("lang") {
            None => self.default_lang.clone(),
            Some(item) => {
                let at = item_line(self.text, item).or(line);
                let Some(tag) = item.as_str() else {
                    self.fail(at, Some(id), "wrong_type:lang");
                    return None;
                };
                if tag.is_empty() || tag == "*" {
                    None
                } else {
                    let Some(norm) = crate::lang::normalize_tag(tag) else {
                        self.fail(at, Some(id), format!("bad_lang:{tag}"));
                        return None;
                    };
                    Some(norm.to_string())
                }
            }
        };

        let norm_pattern = match check_text_fields(&pattern, &replace, self.limits) {
            Ok(p) => p,
            Err(msg) => {
                let kind = if msg.starts_with("limit_") {
                    DiagKind::Limit
                } else {
                    DiagKind::Rule
                };
                self.diags
                    .push(diag(self.source, line, Some(id), kind, msg));
                return None;
            }
        };

        if kind == RuleKind::Regex {
            if self.regex_seen >= self.limits.max_regex_rules {
                self.diags.push(diag(
                    self.source,
                    line,
                    Some(id),
                    DiagKind::Limit,
                    format!("too_many_regex:{}", self.limits.max_regex_rules),
                ));
                return None;
            }
            if let Err(msg) = build_regex(&norm_pattern, case, self.limits) {
                self.diags
                    .push(diag(self.source, line, Some(id), DiagKind::Regex, msg));
                return None;
            }
            self.regex_seen += 1;
        }

        Some(Rule {
            id,
            kind,
            pattern,
            replace,
            case,
            lang,
        })
    }
}

/// Convert an NVDA wildcard pattern (`*` = any run, `?` = one character) to a Rust regex
/// (ADR-0017 IM-2). The result is unanchored; the caller rejects empty matches at compile.
pub fn wildcard_to_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut literal = String::new();
    let flush = |literal: &mut String, out: &mut String| {
        if !literal.is_empty() {
            out.push_str(&regex::escape(literal));
            literal.clear();
        }
    };
    for c in pattern.chars() {
        match c {
            '*' => {
                flush(&mut literal, &mut out);
                out.push_str(".*");
            }
            '?' => {
                flush(&mut literal, &mut out);
                out.push('.');
            }
            _ => literal.push(c),
        }
    }
    flush(&mut literal, &mut out);
    out
}
