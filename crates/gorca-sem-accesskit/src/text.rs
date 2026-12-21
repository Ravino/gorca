// SPDX-License-Identifier: GPL-3.0-or-later
//! Text flattening, scalar-offset diffs and cursor anchoring (ADR-0014 section 5.3, N-3).
//!
//! Text runs are never nodes: an adapter or test producer flattens all descendant runs of a
//! text container into one [`TextData`], with inline objects becoming U+FFFC. Cursors and
//! carets anchor to `(container LocalId, scalar offset)`; the container's interned key is stable
//! across text edits, so a prepended run never changes the cursor's node identity.

use std::fmt;

use gorca_model::LocalId;

use crate::contract::TextData;

/// One flattened child run of a text container.
#[derive(Clone, PartialEq, Eq)]
pub enum TextRun {
    /// A run of text.
    Text(String),
    /// An inline non-text object: flattened to U+FFFC (object replacement character).
    Object,
}

impl fmt::Debug for TextRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextRun::Text(s) => f
                .debug_tuple("TextRun::Text")
                .field(&format_args!("{} chars", s.chars().count()))
                .finish(),
            TextRun::Object => f.write_str("TextRun::Object"),
        }
    }
}

/// Number of Unicode scalar values in `s`.
pub fn scalar_count(s: &str) -> u32 {
    u32::try_from(s.chars().count()).unwrap_or(u32::MAX)
}

/// Clamp a scalar offset into `[0, len]`.
pub fn clamp_offset(offset: u32, len: u32) -> u32 {
    offset.min(len)
}

/// The scalar offset at which each run begins in the flattened text.
pub fn run_starts(runs: &[TextRun]) -> Vec<u32> {
    let mut out = Vec::with_capacity(runs.len());
    let mut at = 0u32;
    for run in runs {
        out.push(at);
        let len = match run {
            TextRun::Text(s) => scalar_count(s),
            TextRun::Object => 1,
        };
        at = at.saturating_add(len);
    }
    out
}

/// Flatten descendant text runs in document order into one container [`TextData`].
///
/// `value` concatenates the run texts and the U+FFFC placeholder of each inline object.
/// `word_starts` marks the scalar offset of each word: a non-whitespace run, with an inline
/// object a token of its own. `caret`, `selections` and `lines` start empty; the producer
/// supplies them in scalar offsets.
pub fn flatten_text_runs(runs: &[TextRun]) -> TextData {
    let mut value = String::new();
    let mut word_starts: Vec<u32> = Vec::new();
    let mut at = 0u32;
    let mut prev_ws = true;
    let mut prev_obj = false;
    for run in runs {
        match run {
            TextRun::Text(s) => {
                for c in s.chars() {
                    let ws = c.is_whitespace();
                    if !ws && (prev_ws || prev_obj) {
                        word_starts.push(at);
                    }
                    value.push(c);
                    at = at.saturating_add(1);
                    prev_ws = ws;
                    prev_obj = false;
                }
            }
            TextRun::Object => {
                word_starts.push(at);
                value.push('\u{FFFC}');
                at = at.saturating_add(1);
                prev_ws = false;
                prev_obj = true;
            }
        }
    }
    TextData {
        value,
        word_starts: Some(word_starts),
        caret: None,
        selections: Vec::new(),
        lines: None,
    }
}

/// A scalar-offset text change within one container.
#[derive(Clone, PartialEq, Eq)]
pub enum TextDiff {
    Insert {
        offset: u32,
        text: String,
    },
    Delete {
        offset: u32,
        len: u32,
    },
    Replace {
        offset: u32,
        deleted: u32,
        inserted: String,
    },
}

impl TextDiff {
    /// Replace a prefix of `old` with the inserted text; checked against scalar bounds.
    pub fn apply(&self, old: &str) -> Option<String> {
        let chars: Vec<char> = old.chars().collect();
        let (offset, deleted, inserted): (u32, u32, &str) = match self {
            TextDiff::Insert { offset, text } => (*offset, 0, text.as_str()),
            TextDiff::Delete { offset, len } => (*offset, *len, ""),
            TextDiff::Replace {
                offset,
                deleted,
                inserted,
            } => (*offset, *deleted, inserted.as_str()),
        };
        let at = usize::try_from(offset).ok()?;
        let del = usize::try_from(deleted).ok()?;
        let end = at.checked_add(del)?;
        if end > chars.len() {
            return None;
        }
        let mut out = String::new();
        for c in codes(&chars[..at]) {
            out.push(c);
        }
        out.push_str(inserted);
        for c in codes(&chars[end..]) {
            out.push(c);
        }
        Some(out)
    }
}

fn codes(slice: &[char]) -> impl Iterator<Item = char> + '_ {
    slice.iter().copied()
}

impl fmt::Debug for TextDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextDiff::Insert { offset, text } => f
                .debug_struct("TextDiff::Insert")
                .field("offset", offset)
                .field("chars", &text.chars().count())
                .finish(),
            TextDiff::Delete { offset, len } => f
                .debug_struct("TextDiff::Delete")
                .field("offset", offset)
                .field("len", len)
                .finish(),
            TextDiff::Replace {
                offset,
                deleted,
                inserted,
            } => f
                .debug_struct("TextDiff::Replace")
                .field("offset", offset)
                .field("deleted", deleted)
                .field("chars", &inserted.chars().count())
                .finish(),
        }
    }
}

/// The scalar prefix/suffix diff of two versions of one container's text. `None` when equal.
pub fn diff_text(old: &str, new: &str) -> Option<TextDiff> {
    if old == new {
        return None;
    }
    let mut prefix = 0u32;
    let mut old_it = old.chars();
    let mut new_it = new.chars();
    loop {
        match (old_it.next(), new_it.next()) {
            (Some(a), Some(b)) if a == b => prefix = prefix.saturating_add(1),
            _ => break,
        }
    }
    let old_len = scalar_count(old);
    let new_len = scalar_count(new);
    let old_rest = old_len.saturating_sub(prefix);
    let new_rest = new_len.saturating_sub(prefix);
    let max_suffix = old_rest.min(new_rest);
    let old_rev = old.chars().rev().take(max_suffix as usize);
    let new_rev = new.chars().rev().take(max_suffix as usize);
    let mut suffix = 0u32;
    for (a, b) in old_rev.zip(new_rev) {
        if a == b {
            suffix = suffix.saturating_add(1);
        } else {
            break;
        }
    }
    let deleted = old_rest.saturating_sub(suffix);
    let inserted = new_rest.saturating_sub(suffix);
    let skip = usize::try_from(prefix).unwrap_or(usize::MAX);
    let take = usize::try_from(inserted).unwrap_or(0);
    let inserted_text: String = new.chars().skip(skip).take(take).collect();
    if deleted == 0 {
        Some(TextDiff::Insert {
            offset: prefix,
            text: inserted_text,
        })
    } else if inserted == 0 {
        Some(TextDiff::Delete {
            offset: prefix,
            len: deleted,
        })
    } else {
        Some(TextDiff::Replace {
            offset: prefix,
            deleted,
            inserted: inserted_text,
        })
    }
}

/// A cursor/caret anchored to a text container node and a Unicode scalar offset (N-3).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct CursorAnchor {
    pub container: LocalId,
    pub offset: u32,
}

impl CursorAnchor {
    /// Clamp the offset to the container's current scalar length.
    #[must_use]
    pub fn clamped(mut self, scalar_len: u32) -> CursorAnchor {
        self.offset = clamp_offset(self.offset, scalar_len);
        self
    }

    /// Clamp the offset in place.
    pub fn clamp_in_place(&mut self, scalar_len: u32) {
        self.offset = clamp_offset(self.offset, scalar_len);
    }
}

impl TextData {
    /// Anchor a scalar offset to this text's container, clamped to the current length.
    pub fn anchor_at(&self, container: LocalId, offset: u32) -> CursorAnchor {
        CursorAnchor {
            container,
            offset: clamp_offset(offset, self.scalar_len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_mixes_bmp_astral_and_inline_objects() {
        let runs = [
            TextRun::Text("Hi \u{1F600}".to_owned()),
            TextRun::Object,
            TextRun::Text("e\u{301}nd".to_owned()),
        ];
        let flat = flatten_text_runs(&runs);
        assert_eq!(flat.value, "Hi \u{1F600}\u{FFFC}e\u{301}nd");
        assert_eq!(flat.scalar_len(), 9);
        assert_eq!(run_starts(&runs), vec![0, 4, 5]);
        let ws = flat.word_starts.as_ref().expect("word starts");
        assert_eq!(ws, &vec![0, 3, 4, 5]);
    }

    #[test]
    fn diff_round_trips_scalar_insert_delete_replace() {
        for (a, b) in [
            ("hello", "hello world"),
            ("hello world", "hello"),
            ("a\u{1F600}b", "a\u{1F600}xb"),
            ("\u{1F600}\u{1F601}", "x"),
            ("", "abc"),
            ("abc", ""),
        ] {
            let d = diff_text(a, b).expect("different");
            assert_eq!(d.apply(a).as_deref(), Some(b), "{a:?} -> {b:?}: {d:?}");
        }
        assert!(diff_text("same", "same").is_none());
    }
}
