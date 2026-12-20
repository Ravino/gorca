// SPDX-License-Identifier: GPL-3.0-or-later
//! Document find surface: build a [`FindIndex`] from one published [`WebDoc`] snapshot.
//!
//! Sensitive nodes (password fields and their subtrees) are replaced by NUL sentinels without
//! ever reading their text; obvious-secret lines (X-11) are dropped the same way. The snapshot is
//! borrowed for the build only: the caller takes `DocRead::snapshot()` in or next to the build
//! task and drops it before the index is shared, so no long-lived `Arc<WebDoc>` is held.

use std::sync::atomic::{AtomicU64, Ordering};

use gorca_doc::web::{NodeFlags, WebDoc};
use gorca_text::fold::FoldedText;

use super::{FindIndex, MAX_INDEX_SCALARS, SecretLines};

const CANCEL_CHECK_EVERY: usize = 512;

/// Build the folded index of `doc` at `doc.revision()`. Returns `None` when `generation` is no
/// longer current (the build was cancelled).
pub fn build_doc_index(doc: &WebDoc, cancel: &AtomicU64, generation: u64) -> Option<FindIndex> {
    let rev = doc.revision();
    let Some(root) = doc.root() else {
        return Some(FindIndex::from_doc_parts(FoldedText::new(), rev, false));
    };
    let mut builder = DocBuilder::new();
    let mut offset = 0u32;
    let mut seen = 0usize;
    for id in doc.preorder_from(root) {
        seen += 1;
        if seen.is_multiple_of(CANCEL_CHECK_EVERY) && cancel.load(Ordering::Relaxed) != generation {
            return None;
        }
        let Some(own) = doc.own_len(id) else {
            continue;
        };
        let start = offset;
        offset = offset.saturating_add(own);
        if own == 0 {
            continue;
        }
        if builder.truncated() {
            break;
        }
        let flags = doc.node(id).map_or(NodeFlags::NONE, |v| v.flags);
        let secret = crate::speakable::secret(doc, id);
        if secret {
            builder.push_excluded(own, start, flags);
        } else {
            let text = crate::speakable::text_in(doc, start, start.saturating_add(own));
            if !builder.push_text(&text, start, cancel, generation) {
                return None;
            }
        }
    }
    builder.finish(cancel, generation)?;
    let truncated = builder.truncated();
    Some(FindIndex::from_doc_parts(builder.folded, rev, truncated))
}

struct DocBuilder {
    folded: FoldedText,
    line: Vec<(char, u32)>,
    filter: SecretLines,
    truncated: bool,
}

impl DocBuilder {
    fn new() -> Self {
        Self {
            folded: FoldedText::new(),
            line: Vec::new(),
            filter: SecretLines::default(),
            truncated: false,
        }
    }

    fn truncated(&self) -> bool {
        self.truncated
    }

    /// Push one excluded node contribution. Its structural line breaks are known from the node
    /// flags (never from the secret text), so a block-level secret field still separates the
    /// visible lines around it; its body stays NUL sentinels.
    fn push_excluded(&mut self, scalars: u32, base: u32, flags: NodeFlags) {
        if self.truncated {
            return;
        }
        let hidden = flags.contains(NodeFlags::HIDDEN);
        let before = !hidden && flags.contains(NodeFlags::BREAK_BEFORE);
        let after = !hidden && flags.contains(NodeFlags::BREAK_AFTER);
        let mut pos = 0u32;
        if before {
            self.push_newline(base);
            pos = pos.saturating_add(1);
        }
        let trailing = u32::from(after);
        let body = scalars.saturating_sub(pos).saturating_sub(trailing);
        if body > 0 {
            let room = MAX_INDEX_SCALARS
                .saturating_sub(self.folded.orig.len().saturating_add(self.line.len()));
            if usize::try_from(body).unwrap_or(usize::MAX) > room {
                self.truncated = true;
                return;
            }
            for i in 0..body {
                self.line
                    .push(('\0', base.saturating_add(pos).saturating_add(i)));
            }
            pos = pos.saturating_add(body);
        }
        if after && pos < scalars {
            self.push_newline(base.saturating_add(pos));
        }
    }

    fn push_newline(&mut self, orig: u32) {
        if self.truncated {
            return;
        }
        self.flush_line();
        if self.truncated {
            return;
        }
        if self.folded.orig.len() >= MAX_INDEX_SCALARS {
            self.truncated = true;
            return;
        }
        self.folded.text.push('\n');
        self.folded.orig.push(orig);
    }

    fn push_text(&mut self, text: &str, base: u32, cancel: &AtomicU64, generation: u64) -> bool {
        let mut n = 0u32;
        for c in text.chars() {
            if n.is_multiple_of(4096) && cancel.load(Ordering::Relaxed) != generation {
                return false;
            }
            let orig = base.saturating_add(n);
            n = n.saturating_add(1);
            if c == '\n' {
                self.push_newline(orig);
                if self.truncated {
                    return true;
                }
            } else {
                self.line.push((c, orig));
                if self.folded.orig.len().saturating_add(self.line.len()) > MAX_INDEX_SCALARS {
                    self.truncated = true;
                    return true;
                }
            }
        }
        true
    }

    fn finish(&mut self, cancel: &AtomicU64, generation: u64) -> Option<()> {
        if cancel.load(Ordering::Relaxed) != generation {
            return None;
        }
        self.flush_line();
        Some(())
    }

    fn flush_line(&mut self) {
        if self.line.is_empty() {
            return;
        }
        let has_excluded = self.line.iter().any(|(c, _)| *c == '\0');
        let classified: String = self
            .line
            .iter()
            .map(|(c, _)| if *c == '\0' { 'x' } else { *c })
            .collect();
        // An inline secret field after a visible prompt (for example "Enter PIN: " followed by
        // the field) would otherwise turn the prompt's trailing colon into masked letters and
        // lose the X-11 prompt state for the following lines. Classify the visible prefix before
        // the first sentinel run as well, advancing the stateful filter exactly once.
        let secret_line = if has_excluded {
            let prefix: String = self
                .line
                .iter()
                .take_while(|(c, _)| *c != '\0')
                .map(|(c, _)| *c)
                .collect();
            if crate::terminal::is_secret_prompt(&prefix) {
                self.filter.is_secret(&prefix)
            } else {
                self.filter.is_secret(&classified)
            }
        } else {
            self.filter.is_secret(&classified)
        };
        if secret_line {
            let room = MAX_INDEX_SCALARS.saturating_sub(self.folded.orig.len());
            if self.line.len() > room {
                self.truncated = true;
            }
            for &(_, orig) in self.line.iter().take(room) {
                self.folded.text.push('\0');
                self.folded.orig.push(orig);
            }
        } else if has_excluded {
            // A sensitive node inline with visible text: only its own characters are masked, so
            // the rest of the line stays searchable and no query can cross the masked run.
            let mut i = 0usize;
            while i < self.line.len() {
                if self.line[i].0 == '\0' {
                    append_excluded_one(&mut self.folded, &mut self.truncated, self.line[i].1);
                    i += 1;
                    continue;
                }
                let start_i = i;
                while i < self.line.len() && self.line[i].0 != '\0' {
                    i += 1;
                }
                append_segment(
                    &mut self.folded,
                    &mut self.truncated,
                    &self.line[start_i..i],
                );
                if self.truncated {
                    break;
                }
            }
        } else {
            append_segment(&mut self.folded, &mut self.truncated, &self.line);
        }
        self.line.clear();
    }
}

fn append_excluded_one(folded: &mut FoldedText, truncated: &mut bool, orig: u32) {
    if folded.orig.len() >= MAX_INDEX_SCALARS {
        *truncated = true;
        return;
    }
    folded.text.push('\0');
    folded.orig.push(orig);
}

fn append_segment(folded: &mut FoldedText, truncated: &mut bool, segment: &[(char, u32)]) {
    if segment.is_empty() {
        return;
    }
    let start = segment[0].1;
    let contiguous = segment
        .iter()
        .enumerate()
        .all(|(i, (_, o))| *o == start.saturating_add(u32::try_from(i).unwrap_or(u32::MAX)));
    let mut tmp = FoldedText::new();
    if contiguous {
        let line: String = segment.iter().map(|(c, _)| *c).collect();
        tmp.push(&line, start);
    } else {
        for &(c, orig) in segment {
            tmp.push_scalar(c, orig);
        }
    }
    let room = MAX_INDEX_SCALARS.saturating_sub(folded.orig.len());
    if tmp.orig.len() > room {
        *truncated = true;
    }
    let take = tmp.orig.len().min(room);
    if take < tmp.orig.len() {
        let text: String = tmp.text.chars().take(take).collect();
        folded.text.push_str(&text);
    } else {
        folded.text.push_str(&tmp.text);
    }
    folded.orig.extend_from_slice(&tmp.orig[..take]);
}
