// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic extractive MMR gist (`gist.v1`, ADR-0039 §6, 0.9c).
//!
//! The helper is pure and bounded. It accepts only privacy-approved sentence candidates:
//! candidates marked secret or redacted are dropped fail-closed before tokenisation. MMR uses
//! exact integer scoring (document-frequency centrality relevance minus Jaccard redundancy),
//! deterministic tie-breaks by `(source_index, sentence_index, text)` and always reports the
//! extraction scope and length disclosure.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::ContentError;

/// Version of the gist helper.
pub const GIST_VERSION: &str = "gist.v1";
/// Default sentence cap for a basic gist.
pub const GIST_BASIC_SENTENCES: usize = 3;
/// Default sentence cap for an expanded gist.
pub const GIST_EXPANDED_SENTENCES: usize = 8;
/// Hard bound on selected sentences.
pub const GIST_MAX_SENTENCES: usize = 16;
/// Default total character budget of a basic gist.
pub const GIST_BASIC_CHARS: usize = 600;
/// Default total character budget of an expanded gist.
pub const GIST_EXPANDED_CHARS: usize = 1600;
/// Hard bound on total included characters.
pub const GIST_MAX_CHARS: usize = 4096;
/// Default per-sentence character cap.
pub const GIST_MAX_SENTENCE_CHARS: usize = 280;
/// Hard bound on input candidates.
pub const GIST_MAX_CANDIDATES: usize = 512;

/// Explicit extraction scope shown by the chooser/disclosure.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum GistScopeKind {
    /// Whole current document.
    Document,
    /// Current review section/block.
    Section,
    /// Current selection.
    Selection,
}

impl GistScopeKind {
    /// Stable diagnostic name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            GistScopeKind::Document => "document",
            GistScopeKind::Section => "section",
            GistScopeKind::Selection => "selection",
        }
    }
}

/// Bounded MMR/scope parameters.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GistParams {
    /// Helper version.
    pub version: &'static str,
    /// Basic gist sentence cap.
    pub basic_sentences: usize,
    /// Expanded gist sentence cap.
    pub expanded_sentences: usize,
    /// Basic gist total character budget.
    pub basic_chars: usize,
    /// Expanded gist total character budget.
    pub expanded_chars: usize,
    /// Per-sentence character cap.
    pub max_sentence_chars: usize,
    /// MMR lambda in per-mille (`0..=1000`); higher favours relevance.
    pub lambda_milli: u16,
    /// Maximum candidate records accepted.
    pub max_candidates: usize,
}

impl GistParams {
    /// Default v1 parameters.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            version: GIST_VERSION,
            basic_sentences: GIST_BASIC_SENTENCES,
            expanded_sentences: GIST_EXPANDED_SENTENCES,
            basic_chars: GIST_BASIC_CHARS,
            expanded_chars: GIST_EXPANDED_CHARS,
            max_sentence_chars: GIST_MAX_SENTENCE_CHARS,
            lambda_milli: 700,
            max_candidates: GIST_MAX_CANDIDATES,
        }
    }

    fn valid(self) -> bool {
        self.version == GIST_VERSION
            && self.basic_sentences > 0
            && self.basic_sentences <= self.expanded_sentences
            && self.expanded_sentences <= GIST_MAX_SENTENCES
            && self.basic_chars >= self.max_sentence_chars
            && self.expanded_chars >= self.basic_chars
            && self.expanded_chars <= GIST_MAX_CHARS
            && self.max_sentence_chars > 0
            && self.max_sentence_chars <= GIST_MAX_CHARS
            && self.lambda_milli <= 1000
            && self.max_candidates > 0
            && self.max_candidates <= GIST_MAX_CANDIDATES
    }
}

impl Default for GistParams {
    fn default() -> Self {
        Self::v1()
    }
}

/// One privacy-filtered input text block. Secret or redacted inputs are dropped fail-closed and
/// counted in the disclosure; their text is never tokenised or returned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GistCandidate {
    /// Stable source order (e.g. document node index).
    pub source_index: u32,
    /// Already privacy-approved text; ignored when `secret` or `redacted` is true.
    pub text: String,
    /// True when the source node is secret/sensitive (dropped fail-closed).
    pub secret: bool,
    /// True when the source node was redacted/masked (dropped fail-closed).
    pub redacted: bool,
}

/// One selected sentence with its source provenance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GistSentence {
    /// Source block index.
    pub source_index: u32,
    /// Sentence ordinal in source order (0-based).
    pub sentence_index: u32,
    /// Deterministic display/speech text.
    pub text: String,
    /// Character count of `text`.
    pub chars: u32,
}

/// Scope and length disclosure. Always present; callers render the localized wording.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GistDisclosure {
    /// Extraction scope.
    pub scope: GistScopeKind,
    /// Whether the expanded limit was used.
    pub expanded: bool,
    /// Number of candidate records supplied.
    pub candidates: u32,
    /// Number of usable sentences after privacy filtering.
    pub available_sentences: u32,
    /// Number of selected sentences.
    pub included_sentences: u32,
    /// Characters available after privacy filtering and per-sentence clipping.
    pub available_chars: u32,
    /// Characters included in the gist.
    pub included_chars: u32,
    /// True when usable sentences were not all included.
    pub truncated: bool,
    /// Number of secret candidates dropped.
    pub filtered_secret: u32,
    /// Number of redacted candidates dropped.
    pub filtered_redacted: u32,
    /// Number of empty candidates dropped.
    pub filtered_empty: u32,
}

/// Deterministic extractive gist result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gist {
    /// Helper version.
    pub version: &'static str,
    /// Selected sentences in source order.
    pub sentences: Vec<GistSentence>,
    /// Scope/length disclosure.
    pub disclosure: GistDisclosure,
}

struct SentenceWork {
    source_index: u32,
    sentence_index: u32,
    text: String,
    chars: usize,
    tokens: BTreeSet<String>,
    relevance_milli: i64,
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        let terminal = matches!(ch, '.' | '!' | '?' | '…' | '。' | '！' | '？');
        if terminal {
            let end = byte_idx + ch.len_utf8();
            let next_is_space_or_end = chars
                .get(i + 1)
                .is_none_or(|&(_, next)| next.is_whitespace());
            if next_is_space_or_end {
                let raw = &text[start..end];
                let cleaned = collapse_whitespace(raw);
                if !cleaned.is_empty() {
                    out.push(cleaned);
                }
                start = end;
                i += 1;
                while i < chars.len() && chars[i].1.is_whitespace() {
                    start = chars[i].0 + chars[i].1.len_utf8();
                    i += 1;
                }
                continue;
            }
        }
        i += 1;
    }
    if start < text.len() {
        let cleaned = collapse_whitespace(&text[start..]);
        if !cleaned.is_empty() {
            out.push(cleaned);
        }
    }
    out
}

fn collapse_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !in_space && !out.is_empty() {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(ch);
            in_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

fn tokens_of(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            out.insert(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.insert(current);
    }
    out
}

fn jaccard_milli(a: &BTreeSet<String>, b: &BTreeSet<String>) -> i64 {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let inter = i64::try_from(a.intersection(b).count()).unwrap_or(0);
    let union = i64::try_from(a.union(b).count()).unwrap_or(0);
    if union == 0 { 0 } else { inter * 1000 / union }
}

fn same_order(a: &SentenceWork, b: &SentenceWork) -> std::cmp::Ordering {
    a.source_index
        .cmp(&b.source_index)
        .then_with(|| a.sentence_index.cmp(&b.sentence_index))
        .then_with(|| a.text.cmp(&b.text))
}

/// Extract a deterministic MMR gist from privacy-filtered candidates.
///
/// # Errors
/// [`ContentError::InvalidGist`] for invalid parameters or too many candidate records.
pub fn extractive_gist(
    candidates: &[GistCandidate],
    scope: GistScopeKind,
    expanded: bool,
    params: &GistParams,
) -> Result<Gist, ContentError> {
    if !params.valid() || candidates.len() > params.max_candidates {
        return Err(ContentError::InvalidGist);
    }
    let mut filtered_secret = 0u32;
    let mut filtered_redacted = 0u32;
    let mut filtered_empty = 0u32;
    let mut work: Vec<SentenceWork> = Vec::new();
    let mut per_source: BTreeMap<u32, u32> = BTreeMap::new();
    for candidate in candidates {
        if candidate.secret {
            filtered_secret = filtered_secret.saturating_add(1);
            continue;
        }
        if candidate.redacted {
            filtered_redacted = filtered_redacted.saturating_add(1);
            continue;
        }
        if candidate.text.trim().is_empty() {
            filtered_empty = filtered_empty.saturating_add(1);
            continue;
        }
        let mut ordinal = *per_source.get(&candidate.source_index).unwrap_or(&0);
        for raw in split_sentences(&candidate.text) {
            let text = clip_chars(&raw, params.max_sentence_chars);
            if text.is_empty() {
                continue;
            }
            let tokens = tokens_of(&text);
            let chars = text.chars().count();
            work.push(SentenceWork {
                source_index: candidate.source_index,
                sentence_index: ordinal,
                text,
                chars,
                tokens,
                relevance_milli: 0,
            });
            ordinal = ordinal.saturating_add(1);
        }
        per_source.insert(candidate.source_index, ordinal);
    }
    if work.is_empty() {
        return Ok(Gist {
            version: GIST_VERSION,
            sentences: Vec::new(),
            disclosure: GistDisclosure {
                scope,
                expanded,
                candidates: u32::try_from(candidates.len()).unwrap_or(u32::MAX),
                available_sentences: 0,
                included_sentences: 0,
                available_chars: 0,
                included_chars: 0,
                truncated: false,
                filtered_secret,
                filtered_redacted,
                filtered_empty,
            },
        });
    }
    // Document-frequency centrality, deterministic integer relevance.
    let mut doc_freq: BTreeMap<String, i64> = BTreeMap::new();
    for sentence in &work {
        for token in &sentence.tokens {
            *doc_freq.entry(token.clone()).or_insert(0) += 1;
        }
    }
    let mut max_rel = 0i64;
    for sentence in &mut work {
        let centrality: i64 = sentence
            .tokens
            .iter()
            .map(|token| doc_freq.get(token).copied().unwrap_or(0))
            .sum();
        let lead = if sentence.source_index == 0 && sentence.sentence_index == 0 {
            2_000
        } else {
            0
        };
        let position_penalty = i64::from(sentence.sentence_index.min(10)) * 20;
        let rel = centrality
            .saturating_mul(1000)
            .saturating_add(lead)
            .saturating_sub(position_penalty)
            .max(0);
        sentence.relevance_milli = rel;
        max_rel = max_rel.max(rel);
    }
    let limit = if expanded {
        params.expanded_sentences
    } else {
        params.basic_sentences
    };
    let char_budget = if expanded {
        params.expanded_chars
    } else {
        params.basic_chars
    };
    let available_chars: usize = work.iter().map(|s| s.chars).sum();
    let mut selected: Vec<usize> = Vec::new();
    let mut used_chars = 0usize;
    let mut used = vec![false; work.len()];
    let mut chosen_tokens: Vec<BTreeSet<String>> = Vec::new();
    while selected.len() < limit {
        let mut best: Option<(i64, usize)> = None;
        for (idx, sentence) in work.iter().enumerate() {
            if used[idx] {
                continue;
            }
            if used_chars.saturating_add(sentence.chars) > char_budget {
                continue;
            }
            let rel = if max_rel > 0 {
                sentence.relevance_milli.saturating_mul(1000) / max_rel
            } else {
                0
            };
            let redundancy = chosen_tokens
                .iter()
                .map(|tokens| jaccard_milli(&sentence.tokens, tokens))
                .max()
                .unwrap_or(0);
            let lambda = i64::from(params.lambda_milli);
            let score = lambda.saturating_mul(rel) - (1000 - lambda).saturating_mul(redundancy);
            let better = match best {
                None => true,
                Some((best_score, best_idx)) => {
                    score > best_score
                        || (score == best_score
                            && same_order(sentence, &work[best_idx]) == std::cmp::Ordering::Less)
                }
            };
            if better {
                best = Some((score, idx));
            }
        }
        let Some((_, idx)) = best else {
            break;
        };
        used[idx] = true;
        used_chars += work[idx].chars;
        chosen_tokens.push(work[idx].tokens.clone());
        selected.push(idx);
    }
    selected.sort_by(|&a, &b| same_order(&work[a], &work[b]));
    let sentences: Vec<GistSentence> = selected
        .iter()
        .map(|&idx| {
            let s = &work[idx];
            GistSentence {
                source_index: s.source_index,
                sentence_index: s.sentence_index,
                text: s.text.clone(),
                chars: u32::try_from(s.chars).unwrap_or(u32::MAX),
            }
        })
        .collect();
    let included_chars: usize = sentences.iter().map(|s| s.chars as usize).sum();
    let truncated = sentences.len() < work.len() || included_chars < available_chars;
    let included_sentences = sentences.len();
    Ok(Gist {
        version: GIST_VERSION,
        sentences,
        disclosure: GistDisclosure {
            scope,
            expanded,
            candidates: u32::try_from(candidates.len()).unwrap_or(u32::MAX),
            available_sentences: u32::try_from(work.len()).unwrap_or(u32::MAX),
            included_sentences: u32::try_from(included_sentences).unwrap_or(u32::MAX),
            available_chars: u32::try_from(available_chars).unwrap_or(u32::MAX),
            included_chars: u32::try_from(included_chars).unwrap_or(u32::MAX),
            truncated,
            filtered_secret,
            filtered_redacted,
            filtered_empty,
        },
    })
}
