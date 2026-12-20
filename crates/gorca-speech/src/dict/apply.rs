// SPDX-License-Identifier: GPL-3.0-or-later
//! One-pass dictionary matcher (ADR-0017 DM-2/DM-6): deterministic leftmost-longest, bounded
//! candidates and output, no intra-layer chaining, no allocation unless a rule matches.

use std::borrow::Cow;
use std::sync::atomic::Ordering;

use aho_corasick::automaton::OverlappingState;
use aho_corasick::{Anchored, Input};
use gorca_text::seg::is_word_char;
use regex::{Captures, Regex};
use smallvec::SmallVec;

use super::{Bucket, CompiledLayer, CompiledRule, RuleKind, lookup_tag, tag_prefixes};

const CANDIDATE_MULT: usize = 4;
const CANDIDATE_EXTRA: usize = 256;
const OUTPUT_HEADROOM: usize = 16 * 1024;

#[derive(Clone, Copy)]
enum RegexCache {
    Uncomputed,
    NoneAfter,
    At { start: usize, end: usize },
}

struct RegexState<'r> {
    rule_idx: usize,
    regex: &'r Regex,
    cache: RegexCache,
}

impl RegexState<'_> {
    /// The regex's leftmost match at `pos`, reusing the cached next match so a regex is not
    /// searched from every scalar of a long non-matching run.
    fn match_at(&mut self, head: &str, pos: usize) -> Option<(usize, usize)> {
        match self.cache {
            RegexCache::Uncomputed => self.search(head, pos),
            RegexCache::NoneAfter => None,
            RegexCache::At { start, end } => match start.cmp(&pos) {
                std::cmp::Ordering::Equal => Some((start, end)),
                std::cmp::Ordering::Greater => None,
                std::cmp::Ordering::Less => self.search(head, pos),
            },
        }
    }

    fn search(&mut self, head: &str, pos: usize) -> Option<(usize, usize)> {
        if let Some(m) = self.regex.find_at(head, pos) {
            let start = m.start();
            let end = m.end();
            self.cache = RegexCache::At { start, end };
            (start == pos).then_some((start, end))
        } else {
            self.cache = RegexCache::NoneAfter;
            None
        }
    }
}

struct FoldEntry {
    folded_start: usize,
    orig_start: usize,
    orig_end: usize,
}

struct Folded {
    text: String,
    entries: Vec<FoldEntry>,
}

impl Folded {
    fn build(s: &str) -> Self {
        let mut text = String::with_capacity(s.len());
        let mut entries = Vec::with_capacity(s.len());
        for (start, c) in s.char_indices() {
            let end = start + c.len_utf8();
            for l in c.to_lowercase() {
                let folded_start = text.len();
                text.push(l);
                entries.push(FoldEntry {
                    folded_start,
                    orig_start: start,
                    orig_end: end,
                });
            }
        }
        Self { text, entries }
    }

    fn orig_to_fold(&self, pos: usize) -> Option<usize> {
        let idx = self.entries.partition_point(|e| e.orig_start < pos);
        self.entries
            .get(idx)
            .filter(|e| e.orig_start == pos)
            .map(|e| e.folded_start)
    }

    /// Map a folded byte span back to original scalar boundaries.
    fn map_span(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        if end <= start {
            return None;
        }
        let si = self.entries.partition_point(|e| e.folded_start < start);
        let first = self.entries.get(si)?;
        if first.folded_start != start {
            return None;
        }
        let ei = self.entries.partition_point(|e| e.folded_start < end);
        let last = self.entries.get(ei.checked_sub(1)?)?;
        Some((first.orig_start, last.orig_end))
    }
}

fn boundary_ok(kind: RuleKind, s: &str, start: usize, end: usize) -> bool {
    match kind {
        RuleKind::Anywhere | RuleKind::Regex => true,
        RuleKind::Word | RuleKind::Prefix | RuleKind::Suffix => {
            let left = s[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !is_word_char(c));
            let right = s[end..].chars().next().is_none_or(|c| !is_word_char(c));
            match kind {
                RuleKind::Word => left && right,
                RuleKind::Prefix => left,
                RuleKind::Suffix => right,
                RuleKind::Anywhere | RuleKind::Regex => true,
            }
        }
    }
}

fn output_cap(input_len: usize) -> usize {
    input_len
        .saturating_add(OUTPUT_HEADROOM)
        .max(input_len.saturating_mul(2))
}

fn truncate_scalar(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
    true
}

/// Append `text` up to `limit`; true when something was dropped.
fn append_limited(buf: &mut String, text: &str, limit: usize) -> bool {
    if text.is_empty() {
        return false;
    }
    if buf.len() >= limit {
        return true;
    }
    let remaining = limit - buf.len();
    if text.len() <= remaining {
        buf.push_str(text);
        return false;
    }
    let mut cut = remaining;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    buf.push_str(&text[..cut]);
    true
}

/// Expand a regex replacement (`$1`..`$9`, `$0`, `$name`, `${...}`, `$$`) into `buf`, bounded
/// by `limit`; true when the expansion was truncated.
fn expand_into(caps: &Captures<'_>, template: &str, buf: &mut String, limit: usize) -> bool {
    let mut truncated = false;
    let mut i = 0usize;
    let bytes = template.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'$' {
            let Some(ch) = template[i..].chars().next() else {
                break;
            };
            truncated |= append_limited(buf, ch.encode_utf8(&mut [0; 4]), limit);
            i += ch.len_utf8();
            continue;
        }
        let Some(&next) = bytes.get(i + 1) else {
            truncated |= append_limited(buf, "$", limit);
            i += 1;
            continue;
        };
        match next {
            b'$' => {
                truncated |= append_limited(buf, "$", limit);
                i += 2;
            }
            b'0'..=b'9' => {
                let idx = usize::from(next - b'0');
                if let Some(m) = caps.get(idx) {
                    truncated |= append_limited(buf, m.as_str(), limit);
                }
                i += 2;
            }
            b'{' => {
                if let Some(rel) = template[i + 2..].find('}') {
                    let name = &template[i + 2..i + 2 + rel];
                    let found = match name.parse::<usize>() {
                        Ok(idx) => caps.get(idx).map(|m| m.as_str()),
                        Err(_) => caps.name(name).map(|m| m.as_str()),
                    };
                    if let Some(text) = found {
                        truncated |= append_limited(buf, text, limit);
                    }
                    i = i + 2 + rel + 1;
                } else {
                    truncated |= append_limited(buf, "$", limit);
                    i += 1;
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                let name = &template[i + 1..j];
                if let Some(m) = caps.name(name) {
                    truncated |= append_limited(buf, m.as_str(), limit);
                }
                i = j;
            }
            _ => {
                truncated |= append_limited(buf, "$", limit);
                i += 1;
            }
        }
    }
    truncated
}

fn best_of(
    current: Option<(usize, u8, usize)>,
    end: usize,
    rule: &CompiledRule,
    rule_idx: usize,
) -> Option<(usize, u8, usize)> {
    let rank = rule.kind.rank();
    let better = match current {
        None => true,
        Some((ce, cr, ci)) => {
            end > ce || (end == ce && (rank > cr || (rank == cr && rule_idx < ci)))
        }
    };
    if better {
        Some((end, rank, rule_idx))
    } else {
        current
    }
}

pub fn apply_layer<'a>(layer: &CompiledLayer, tag: &str, text: &'a str) -> Cow<'a, str> {
    if layer.rules.is_empty() || text.is_empty() {
        return Cow::Borrowed(text);
    }
    let norm = lookup_tag(tag);
    let mut buckets: SmallVec<[&Bucket; 8]> = SmallVec::new();
    if !layer.all.is_empty() {
        buckets.push(&layer.all);
    }
    for prefix in tag_prefixes(norm.as_ref()) {
        if let Some(bucket) = layer.tags.get(prefix)
            && !bucket.is_empty()
        {
            buckets.push(bucket);
        }
    }
    if buckets.is_empty() {
        return Cow::Borrowed(text);
    }

    let max_input = layer.limits.max_input_bytes.max(1);
    let head_len = if text.len() > max_input {
        let mut cut = max_input;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        cut
    } else {
        text.len()
    };
    let head = &text[..head_len];
    let tail = &text[head_len..];
    let cap = output_cap(text.len());
    let scalars = head.chars().count();
    let max_candidates = CANDIDATE_MULT
        .saturating_mul(scalars)
        .saturating_add(CANDIDATE_EXTRA);

    let mut regexes: SmallVec<[RegexState<'_>; 256]> = SmallVec::new();
    let mut need_folded = false;
    for bucket in &buckets {
        for entry in &bucket.regexes {
            regexes.push(RegexState {
                rule_idx: entry.rule_idx,
                regex: &entry.regex,
                cache: RegexCache::Uncomputed,
            });
        }
        if !bucket.folded.is_empty() {
            need_folded = true;
        }
    }
    let folded = need_folded.then(|| Folded::build(head));

    let mut pos = 0usize;
    let mut out: Option<String> = None;
    let mut candidates = 0usize;
    let mut capped_candidates = false;
    let mut capped_output = false;
    let mut stopped_cap = false;

    while pos < head.len() {
        let mut best: Option<(usize, u8, usize)> = None;
        let mut best_regex: Option<&Regex> = None;
        let mut budget_hit = false;

        'buckets: for bucket in &buckets {
            if let Some(ac) = &bucket.exact.ac {
                let mut state = OverlappingState::start();
                let input = Input::new(head).range(pos..).anchored(Anchored::Yes);
                loop {
                    if ac.try_find_overlapping(input.clone(), &mut state).is_err() {
                        break;
                    }
                    let Some(m) = state.get_match() else {
                        break;
                    };
                    if m.start() != pos {
                        continue;
                    }
                    let end = m.end();
                    let pid = m.pattern().as_usize();
                    if let Some(group) = bucket.exact.groups.get(pid) {
                        for &rule_idx in group {
                            if candidates >= max_candidates {
                                budget_hit = true;
                                break 'buckets;
                            }
                            candidates += 1;
                            let rule = &layer.rules[rule_idx];
                            if !boundary_ok(rule.kind, head, pos, end) {
                                continue;
                            }
                            if let Some(new) = best_of(best, end, rule, rule_idx) {
                                best = Some(new);
                                best_regex = None;
                            }
                        }
                    }
                }
            }
            if let (Some(ac), Some(f)) = (&bucket.folded.ac, folded.as_ref()) {
                let Some(fpos) = f.orig_to_fold(pos) else {
                    continue;
                };
                let mut state = OverlappingState::start();
                let input = Input::new(&f.text).range(fpos..).anchored(Anchored::Yes);
                loop {
                    if ac.try_find_overlapping(input.clone(), &mut state).is_err() {
                        break;
                    }
                    let Some(m) = state.get_match() else {
                        break;
                    };
                    if m.start() != fpos {
                        continue;
                    }
                    let Some((start, end)) = f.map_span(m.start(), m.end()) else {
                        continue;
                    };
                    if start != pos || end <= pos {
                        continue;
                    }
                    let pid = m.pattern().as_usize();
                    if let Some(group) = bucket.folded.groups.get(pid) {
                        for &rule_idx in group {
                            if candidates >= max_candidates {
                                budget_hit = true;
                                break 'buckets;
                            }
                            candidates += 1;
                            let rule = &layer.rules[rule_idx];
                            if !boundary_ok(rule.kind, head, pos, end) {
                                continue;
                            }
                            if let Some(new) = best_of(best, end, rule, rule_idx) {
                                best = Some(new);
                                best_regex = None;
                            }
                        }
                    }
                }
            }
        }

        if !budget_hit {
            for state in &mut regexes {
                let Some((start, end)) = state.match_at(head, pos) else {
                    continue;
                };
                if start != pos {
                    continue;
                }
                if candidates >= max_candidates {
                    budget_hit = true;
                    break;
                }
                candidates += 1;
                let rule_idx = state.rule_idx;
                let rule = &layer.rules[rule_idx];
                if head[pos..end].contains(['\n', '\r']) {
                    continue;
                }
                let re = state.regex;
                if let Some(new) = best_of(best, end, rule, rule_idx) {
                    best = Some(new);
                    best_regex = Some(re);
                }
            }
        }

        if budget_hit {
            capped_candidates = true;
            if let Some(buf) = out.as_mut()
                && append_limited(buf, &head[pos..], cap)
            {
                capped_output = true;
            }
            pos = head.len();
            break;
        }

        if let Some((end, _, rule_idx)) = best
            && end > pos
            && end <= head.len()
        {
            let rule = &layer.rules[rule_idx];
            let buf = out.get_or_insert_with(|| {
                let mut s = String::with_capacity(head.len().saturating_add(16));
                append_limited(&mut s, &head[..pos], cap);
                s
            });
            let truncated = if let Some(re) = best_regex {
                if let Some(caps) = re.captures_at(head, pos) {
                    let limit = buf
                        .len()
                        .saturating_add(layer.limits.max_replace_bytes)
                        .min(cap);
                    expand_into(&caps, &rule.replace, buf, limit)
                } else {
                    append_limited(buf, &rule.replace, cap)
                }
            } else {
                append_limited(buf, &rule.replace, cap)
            };
            if truncated {
                capped_output = true;
                stopped_cap = true;
                break;
            }
            pos = end;
            continue;
        }

        // No candidate: copy one scalar and advance.
        let Some(c) = head[pos..].chars().next() else {
            break;
        };
        if let Some(buf) = out.as_mut() {
            if buf.len().saturating_add(c.len_utf8()) > cap {
                capped_output = true;
                stopped_cap = true;
                break;
            }
            buf.push(c);
        }
        pos += c.len_utf8();
    }

    if capped_candidates {
        layer.candidates_capped.fetch_add(1, Ordering::Relaxed);
    }

    let Some(mut buf) = out else {
        if capped_output {
            layer.output_capped.fetch_add(1, Ordering::Relaxed);
        }
        return Cow::Borrowed(text);
    };

    if !stopped_cap {
        if pos < head.len() {
            // Budget hit after a match: the remainder of the processed head is unchanged.
            if append_limited(&mut buf, &head[pos..], cap) {
                capped_output = true;
            }
        }
        if !tail.is_empty() && append_limited(&mut buf, tail, cap) {
            capped_output = true;
        }
    }
    if truncate_scalar(&mut buf, cap) {
        capped_output = true;
    }
    if capped_output {
        layer.output_capped.fetch_add(1, Ordering::Relaxed);
    }
    Cow::Owned(buf)
}
