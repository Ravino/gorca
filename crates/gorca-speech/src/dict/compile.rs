// SPDX-License-Identifier: GPL-3.0-or-later
//! Dictionary compiler: NFC patterns, Aho-Corasick literals, bounded regexes, language buckets.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use aho_corasick::{AhoCorasick, MatchKind, StartKind};
use regex::{Regex, RegexBuilder};
use smallvec::SmallVec;
use unicode_normalization::UnicodeNormalization;

use super::{
    Bucket, CompiledLayer, CompiledRule, DiagKind, DictDiag, Limits, LiteralAc, RegexEntry, Rule,
    RuleKind,
};

pub(crate) fn nfc(s: &str) -> String {
    if unicode_normalization::is_nfc(s) {
        s.to_owned()
    } else {
        s.nfc().collect()
    }
}

/// Validate a rule's pattern and replacement (DF-2) and return the NFC pattern.
/// The error carries a machine message whose prefix is the stable code.
pub(crate) fn check_text_fields(
    pattern: &str,
    replace: &str,
    limits: &Limits,
) -> Result<String, String> {
    if pattern.chars().any(|c| c.is_control() && c != '\t') {
        return Err("control_pattern".to_owned());
    }
    if pattern.contains(['\n', '\r']) {
        return Err("newline_pattern".to_owned());
    }
    if replace.chars().any(|c| c.is_control() && c != '\t') {
        return Err("control_replace".to_owned());
    }
    if replace.contains(['\n', '\r']) {
        return Err("newline_replace".to_owned());
    }
    let norm = nfc(pattern);
    if norm.is_empty() {
        return Err("empty_pattern".to_owned());
    }
    if norm.chars().count() > limits.max_pattern_scalars {
        return Err(format!(
            "limit_pattern_scalars:{}",
            limits.max_pattern_scalars
        ));
    }
    if norm.len() > limits.max_pattern_bytes {
        return Err(format!("limit_pattern_bytes:{}", limits.max_pattern_bytes));
    }
    if replace.chars().count() > limits.max_replace_scalars {
        return Err(format!(
            "limit_replace_scalars:{}",
            limits.max_replace_scalars
        ));
    }
    if replace.len() > limits.max_replace_bytes {
        return Err(format!("limit_replace_bytes:{}", limits.max_replace_bytes));
    }
    Ok(norm)
}

/// Build one bounded regex for a rule: linear-time crate, Unicode, no newline crossing, rejects
/// patterns that match the empty string.
pub(crate) fn build_regex(pattern: &str, case: bool, limits: &Limits) -> Result<Regex, String> {
    let mut b = RegexBuilder::new(pattern);
    b.case_insensitive(!case)
        .unicode(true)
        .dot_matches_new_line(false)
        .size_limit(limits.max_regex_bytes);
    let re = b.build().map_err(|e| format!("regex_compile:{e}"))?;
    if re.is_match("") {
        return Err("regex_empty_match".to_owned());
    }
    Ok(re)
}

/// Lowercase one scalar with Unicode simple case folding (`char::to_lowercase`, ADR-0017 DM-2).
pub(crate) fn fold_scalar(c: char, out: &mut String) {
    for l in c.to_lowercase() {
        out.push(l);
    }
}

pub(crate) fn fold_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        fold_scalar(c, &mut out);
    }
    out
}

struct BucketBuilder {
    exact: Vec<(String, usize)>,
    folded: Vec<(String, usize)>,
    regexes: Vec<RegexEntry>,
}

impl BucketBuilder {
    fn new() -> Self {
        Self {
            exact: Vec::new(),
            folded: Vec::new(),
            regexes: Vec::new(),
        }
    }

    fn build(self) -> Result<(Bucket, usize), String> {
        let (exact, exact_mem) = build_literal(self.exact)?;
        let (folded, folded_mem) = build_literal(self.folded)?;
        let regex_mem: usize = self
            .regexes
            .iter()
            .map(|r| 64 + 8 * r.regex.as_str().len())
            .sum();
        Ok((
            Bucket {
                exact,
                folded,
                regexes: self.regexes,
            },
            exact_mem + folded_mem + regex_mem,
        ))
    }
}

fn build_literal(entries: Vec<(String, usize)>) -> Result<(LiteralAc, usize), String> {
    if entries.is_empty() {
        return Ok((LiteralAc::empty(), 0));
    }
    let mut patterns: Vec<String> = Vec::new();
    let mut groups: Vec<SmallVec<[usize; 1]>> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (pattern, rule_idx) in entries {
        if let Some(pos) = index.get(&pattern) {
            groups[*pos].push(rule_idx);
        } else {
            let pos = patterns.len();
            index.insert(pattern.clone(), pos);
            patterns.push(pattern);
            let mut g = SmallVec::new();
            g.push(rule_idx);
            groups.push(g);
        }
    }
    let ac = AhoCorasick::builder()
        .match_kind(MatchKind::Standard)
        .start_kind(StartKind::Anchored)
        .build(&patterns)
        .map_err(|e| format!("ac_build:{e}"))?;
    let mem = ac.memory_usage();
    Ok((
        LiteralAc {
            ac: Some(ac),
            groups,
        },
        mem,
    ))
}

fn diag(kind: DiagKind, message: String) -> DictDiag {
    DictDiag::new("compile", None, None, kind, message)
}

pub fn compile_rules<L: Borrow<Limits>>(
    rules: &[Rule],
    limits: L,
) -> Result<CompiledLayer, DictDiag> {
    let limits = limits.borrow();
    if rules.len() > limits.max_rules {
        return Err(diag(
            DiagKind::Limit,
            format!("too_many_rules:{}", rules.len()),
        ));
    }
    let mut compiled: Vec<CompiledRule> = Vec::with_capacity(rules.len());
    let mut all = BucketBuilder::new();
    let mut tags: HashMap<String, BucketBuilder> = HashMap::new();
    let mut regex_count = 0usize;
    let mut string_mem = 0usize;

    for rule in rules {
        let pattern = check_text_fields(&rule.pattern, &rule.replace, limits).map_err(|e| {
            diag(
                if e.starts_with("limit_") {
                    DiagKind::Limit
                } else {
                    DiagKind::Rule
                },
                e,
            )
        })?;
        let lang = match &rule.lang {
            None => None,
            Some(tag) if tag == "*" => None,
            Some(tag) => {
                let norm = crate::lang::normalize_tag(tag)
                    .ok_or_else(|| diag(DiagKind::Rule, format!("bad_lang:{tag}")))?;
                Some(norm.to_string())
            }
        };
        let rule_idx = compiled.len();
        let replace = rule.replace.clone();
        let regex = if rule.kind == RuleKind::Regex {
            regex_count += 1;
            if regex_count > limits.max_regex_rules {
                return Err(diag(
                    DiagKind::Limit,
                    format!("too_many_regex:{}", limits.max_regex_rules),
                ));
            }
            Some(build_regex(&pattern, rule.case, limits).map_err(|e| diag(DiagKind::Regex, e))?)
        } else {
            None
        };
        string_mem += pattern.len() + replace.len() + 32;
        compiled.push(CompiledRule {
            id: rule.id,
            kind: rule.kind,
            replace,
        });
        let bucket = match &lang {
            None => &mut all,
            Some(tag) => tags.entry(tag.clone()).or_insert_with(BucketBuilder::new),
        };
        match rule.kind {
            RuleKind::Regex => {
                if let Some(regex) = regex {
                    bucket.regexes.push(RegexEntry { rule_idx, regex });
                }
            }
            RuleKind::Anywhere | RuleKind::Word | RuleKind::Prefix | RuleKind::Suffix => {
                if rule.case {
                    bucket.exact.push((pattern, rule_idx));
                } else {
                    let folded = fold_str(&pattern);
                    if folded.is_empty() {
                        return Err(diag(DiagKind::Rule, "folded_empty_pattern".to_owned()));
                    }
                    bucket.folded.push((folded, rule_idx));
                }
            }
        }
    }

    let (all, mut memory) = all.build().map_err(|e| diag(DiagKind::Limit, e))?;
    let mut tag_buckets: HashMap<String, Bucket> = HashMap::with_capacity(tags.len());
    for (tag, builder) in tags {
        let (bucket, mem) = builder.build().map_err(|e| diag(DiagKind::Limit, e))?;
        memory += mem + tag.len();
        tag_buckets.insert(tag, bucket);
    }
    memory += string_mem;
    if memory > limits.max_layer_bytes {
        return Err(diag(
            DiagKind::Limit,
            format!("layer_too_large:{}", limits.max_layer_bytes),
        ));
    }

    Ok(CompiledLayer {
        rules: compiled,
        all,
        tags: tag_buckets,
        limits: limits.clone(),
        memory_bytes: memory,
        candidates_capped: AtomicU64::new(0),
        output_capped: AtomicU64::new(0),
    })
}

pub(crate) fn compile_builtin(tag: &str, text: &str) -> Result<Arc<CompiledLayer>, DictDiag> {
    let source = super::Source::shipped(tag);
    let parsed = super::parse_file(text, source);
    let limits = Limits::default().for_source(true);
    let layer = compile_rules(&parsed.rules, &limits)?;
    let probes = super::ProbeCorpus::builtin();
    super::check_silence(&layer, &probes)?;
    Ok(Arc::new(layer))
}
