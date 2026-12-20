// SPDX-License-Identifier: GPL-3.0-or-later
//! Filter folding and matching for the chooser (ADR-0034 §2.3).
//!
//! Uses the shared [`gorca_text::fold::fold_search`] (NFC, full case fold, `ё` → `е`) that find
//! also uses (ADR-0034 §2.3, §2.5). Matching is a plain folded substring; prefix matches come
//! first and the order is stable within each group.

use std::sync::atomic::{AtomicU32, Ordering};

use super::types::{FILTER_CHECK_EVERY, FoldedFilter};

/// Fold `text` for filter comparison: NFC, case-folded, `ё` and `Ё` read as `е`.
pub fn filter_fold(text: &str) -> String {
    gorca_text::fold::fold_search(text)
}

/// Build a [`FoldedFilter`] from the raw filter text.
pub fn folded_filter(raw: &str) -> FoldedFilter {
    FoldedFilter::new(filter_fold(raw))
}

/// Match order of `keys` (already folded) under `query` (already folded).
///
/// `None` means the build was cancelled because `generation` is no longer the current generation; the
/// atomic is checked every [`FILTER_CHECK_EVERY`] items.
pub fn match_keys(
    keys: &[String],
    query: &str,
    generation: u32,
    cancel: Option<&AtomicU32>,
) -> Option<Vec<usize>> {
    if query.is_empty() {
        return Some((0..keys.len()).collect());
    }
    let mut prefix = Vec::new();
    let mut other = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        if i % FILTER_CHECK_EVERY == 0
            && cancel.is_some_and(|g| g.load(Ordering::Relaxed) != generation)
        {
            return None;
        }
        if let Some(at) = key.find(query) {
            if at == 0 {
                prefix.push(i);
            } else {
                other.push(i);
            }
        }
    }
    prefix.extend(other);
    Some(prefix)
}

/// Match order of the keys of one page (provisional inline match).
pub fn match_page(keys: &[String], query: &str) -> Vec<usize> {
    match_keys(keys, query, 0, None).unwrap_or_default()
}

/// Is `item` matched by `query` (already folded)? Matches label, detail and an optional extra
/// key such as the command name.
pub fn item_matches(label: &str, detail: Option<&str>, extra: Option<&str>, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let hay = filter_fold(label);
    if hay.contains(query) {
        return true;
    }
    if let Some(d) = detail
        && filter_fold(d).contains(query)
    {
        return true;
    }
    if let Some(e) = extra
        && filter_fold(e).contains(query)
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn folding_is_nfc_case_insensitive_and_reads_yo_as_e() {
        assert_eq!(filter_fold("Ёлка"), "елка");
        assert_eq!(filter_fold("Елка"), "елка");
        assert_eq!(
            filter_fold("e\u{301}"),
            "é",
            "NFC composes decomposed input"
        );
        assert_eq!(filter_fold("É"), "é");
        assert_eq!(filter_fold("Straße"), "strasse");
        assert_eq!(filter_fold("İstanbul"), "istanbul");
    }

    #[test]
    fn matches_are_substring_with_prefix_first_and_stable() {
        let keys: Vec<String> = ["beta alpha", "alpha beta", "gamma", "alphabet"]
            .iter()
            .map(|s| filter_fold(s))
            .collect();
        let order = match_keys(&keys, "alpha", 0, None).unwrap_or_default();
        assert_eq!(
            order,
            vec![1, 3, 0],
            "prefix matches first, stable within groups"
        );
    }

    #[test]
    fn a_stale_generation_stops_a_large_build() {
        let keys: Vec<String> = (0..(FILTER_CHECK_EVERY * 3))
            .map(|i| format!("item {i}"))
            .collect();
        let generation = AtomicU32::new(9);
        let order = match_keys(&keys, "item", 4, Some(&generation));
        assert!(order.is_none());
        generation.store(4, Ordering::Relaxed);
        assert!(match_keys(&keys, "item", 4, Some(&generation)).is_some());
    }
}
