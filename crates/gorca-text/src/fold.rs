// SPDX-License-Identifier: GPL-3.0-or-later
//! Search folding shared by the chooser filter and find (ADR-0034 §2.3, §2.5).
//!
//! One rule for every folded comparison: Unicode NFC, full case folding and `ё`/`Ё` read as `е`.
//! [`FoldedText`] additionally records, for every folded scalar, the scalar offset in the input
//! it came from, so a match in folded text maps back to the original text without searching the
//! original again.

use smallvec::SmallVec;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

use crate::seg::is_mark;

/// Folded text with a scalar map back to the original input.
///
/// `orig[i]` is the scalar offset (in the input pushed with [`FoldedText::push`]) of the input
/// scalar that produced folded scalar `i`. The map is monotonically non-decreasing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FoldedText {
    pub text: String,
    pub orig: Vec<u32>,
}

impl FoldedText {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the content, keeping the allocations.
    pub fn clear(&mut self) {
        self.text.clear();
        self.orig.clear();
    }

    /// Fold `raw` and append it. Every folded scalar maps to `base +` the scalar offset of the
    /// input scalar it came from (not its byte offset).
    pub fn push(&mut self, raw: &str, base: u32) {
        let chars: Vec<char> = raw.chars().collect();
        let mut start = 0usize;
        while start < chars.len() {
            let mut end = start + 1;
            // One starter plus the marks (or Hangul trailing jamo) that compose with it.
            while end < chars.len()
                && continues_cluster(chars[start], chars[end - 1], chars[end], end - start)
            {
                end += 1;
            }
            let cluster: String = chars[start..end].iter().collect();
            let base_off = base.saturating_add(u32::try_from(start).unwrap_or(u32::MAX));
            for norm in cluster.nfc() {
                push_folded(norm, base_off, &mut self.text, &mut self.orig);
            }
            start = end;
        }
    }

    /// Append `scalars` excluded characters as NUL sentinels so a query can never match them or
    /// cross them. Each sentinel maps to the corresponding original scalar offset.
    pub fn push_excluded(&mut self, scalars: u32, base: u32) {
        for i in 0..scalars {
            self.text.push('\0');
            self.orig.push(base.saturating_add(i));
        }
    }

    /// Append one folded scalar whose origin is `orig`.
    pub fn push_scalar(&mut self, c: char, orig: u32) {
        push_folded(c, orig, &mut self.text, &mut self.orig);
    }
}

/// Does the next scalar continue the NFC cluster started by `first`?
fn continues_cluster(first: char, prev: char, next: char, index: usize) -> bool {
    if canonical_combining_class(next) != 0 {
        return true;
    }
    // Hangul Jamo compose across class-0 scalars: L + V (+ T) and LV + T.
    if index == 1 && is_hangul_l(first) && is_hangul_v(next) {
        return true;
    }
    if index == 2 && is_hangul_lv(first, prev) && is_hangul_t(next) {
        return true;
    }
    false
}

fn is_hangul_l(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{115f}' | '\u{a960}'..='\u{a97c}')
}

fn is_hangul_v(c: char) -> bool {
    matches!(c, '\u{1160}'..='\u{11a7}' | '\u{d7b0}'..='\u{d7c6}')
}

fn is_hangul_t(c: char) -> bool {
    matches!(c, '\u{11a8}'..='\u{11ff}' | '\u{d7cb}'..='\u{d7fb}')
}

fn is_hangul_lv(first: char, prev: char) -> bool {
    is_hangul_l(first) && is_hangul_v(prev)
}

/// The folded scalars of one input scalar: full case fold, then `ё` → `е`, marks dropped.
fn fold_scalar(c: char) -> SmallVec<[char; 4]> {
    let mut out = SmallVec::new();
    match c {
        'ё' | 'Ё' => {
            out.push('е');
            return out;
        }
        'ß' | 'ẞ' => {
            out.push('s');
            out.push('s');
            return out;
        }
        'İ' | 'ı' => {
            out.push('i');
            return out;
        }
        'ς' => {
            out.push('σ');
            return out;
        }
        _ => {}
    }
    // Full case folding through upper-then-lower: handles ﬁ, ΐ, ẞ and the rest beyond one-to-one
    // lowercasing. Marks (Turkish İ's dot, decomposed accents after NFC) are dropped so simple
    // comparisons agree.
    for up in c.to_uppercase() {
        for low in up.to_lowercase() {
            if !is_mark(low) {
                out.push(low);
            }
        }
    }
    if out.is_empty() {
        // A standalone mark folds to nothing; keep one scalar so the map has an entry for it.
        out.push(c);
    }
    out
}

fn push_folded(c: char, orig: u32, text: &mut String, map: &mut Vec<u32>) {
    for f in fold_scalar(c) {
        text.push(f);
        map.push(orig);
    }
}

/// Fold `raw` for comparison: NFC, full case fold, `ё` and `Ё` read as `е`.
pub fn fold_search(raw: &str) -> String {
    let mut f = FoldedText::new();
    f.push(raw, 0);
    f.text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_is_nfc_case_folded_and_reads_yo_as_e() {
        assert_eq!(fold_search("Ёлка"), "елка");
        assert_eq!(fold_search("Елка"), "елка");
        assert_eq!(
            fold_search("e\u{301}"),
            "é",
            "NFC composes decomposed input"
        );
        assert_eq!(fold_search("É"), "é");
        assert_eq!(fold_search("Straße"), "strasse");
        assert_eq!(fold_search("STRASSE"), "strasse");
        assert_eq!(fold_search("İstanbul"), "istanbul");
        assert_eq!(fold_search("Istanbul"), "istanbul");
        assert_eq!(
            fold_search("Σίσυφος"),
            "σίσυφοσ",
            "final sigma folds to sigma"
        );
        assert_eq!(
            fold_search("ﬁle"),
            "file",
            "ligature expands under full fold"
        );
    }

    #[test]
    fn the_map_points_back_to_the_original_scalar() {
        // "Ё" → "е" (one scalar), "л" stays, "ß" → "ss" (two folded scalars, same origin).
        let f = {
            let mut f = FoldedText::new();
            f.push("Ёлßx", 10);
            f
        };
        assert_eq!(f.text, "елssx");
        assert_eq!(f.orig, vec![10, 11, 12, 12, 13]);
    }

    #[test]
    fn a_decomposed_character_maps_to_its_starter() {
        let mut f = FoldedText::new();
        f.push("ae\u{301}z", 0);
        assert_eq!(f.text, "aéz");
        assert_eq!(f.orig.first().copied(), Some(0));
        assert_eq!(f.orig.get(1).copied(), Some(1));
        assert_eq!(f.orig.get(2).copied(), Some(3));
    }

    #[test]
    fn excluded_text_never_matches_and_keeps_the_map_lengths_equal() {
        let mut f = FoldedText::new();
        f.push("pre", 0);
        f.push_excluded(3, 3);
        f.push("post", 6);
        assert_eq!(f.text.chars().count(), f.orig.len());
        assert_eq!(f.text.chars().filter(|c| *c == '\0').count(), 3);
        assert!(!f.text.contains("secret"));
        assert_eq!(fold_search("  Secret\t"), "  secret\t");
        assert_eq!(fold_search(""), "");
    }

    #[test]
    fn pushes_are_relative_to_their_base() {
        let mut f = FoldedText::new();
        f.push("ab", 0);
        f.push("ё", 5);
        assert_eq!(f.text, "abе");
        assert_eq!(f.orig, vec![0, 1, 5]);
    }
}
