// SPDX-License-Identifier: GPL-3.0-or-later
//! The single-line prompt state machine (ADR-0034 §2.5).
//!
//! Pure state: grapheme and word editing over a scalar caret, an in-memory history walk with a
//! saved draft, and a submit that ignores an empty line. Echo policy and the find effect live in
//! the Reader; this module only reports what changed.

use gorca_i18n::MsgId as M;

use crate::mode::{PromptId, PromptKind};

/// History entries kept per prompt kind in this run (never persisted).
pub const PROMPT_HISTORY_CAP: usize = 100;

/// Where the history walk stands. `position` is an index into `entries` (oldest first), `None`
/// while editing a fresh line; `saved_draft` is restored on the step past the newest entry.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryCursor {
    pub entries: Vec<String>,
    pub position: Option<usize>,
    pub saved_draft: Option<String>,
}

impl HistoryCursor {
    pub fn new(entries: Vec<String>) -> Self {
        let mut entries = entries;
        if entries.len() > PROMPT_HISTORY_CAP {
            let start = entries.len() - PROMPT_HISTORY_CAP;
            entries.drain(..start);
        }
        Self {
            entries,
            position: None,
            saved_draft: None,
        }
    }

    /// Record a submitted query; an identical consecutive query is not duplicated.
    pub fn record(&mut self, query: &str) {
        if self.entries.last().is_some_and(|last| last == query) {
            self.position = None;
            self.saved_draft = None;
            return;
        }
        if self.entries.len() == PROMPT_HISTORY_CAP {
            self.entries.remove(0);
        }
        self.entries.push(query.to_owned());
        self.position = None;
        self.saved_draft = None;
    }

    fn older(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let next = match self.position {
            None => {
                self.saved_draft = Some(current.to_owned());
                self.entries.len().checked_sub(1)?
            }
            Some(0) => return None,
            Some(p) => p.checked_sub(1)?,
        };
        self.position = Some(next);
        self.entries.get(next).cloned()
    }

    fn newer(&mut self, current: &str) -> Option<String> {
        let position = self.position?;
        if position + 1 < self.entries.len() {
            self.position = Some(position + 1);
            return self.entries.get(position + 1).cloned();
        }
        let _ = current;
        self.position = None;
        let draft = self.saved_draft.take().unwrap_or_default();
        Some(draft)
    }
}

/// Phase of the prompt FSM.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptPhase {
    Editing,
    Submitted { req: u64 },
    Closing,
}

/// What one prompt action changed, for the Reader's echo and find effect.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PromptEdit {
    /// Text inserted at the caret (echo per `echo.typed_characters`).
    pub inserted: Option<String>,
    /// Text removed from the line (echo per `echo.typed_characters`).
    pub removed: Option<String>,
    /// A recalled history line: always spoken in full (not an echo).
    pub recalled: Option<String>,
    /// The caret moved (silent).
    pub caret_moved: bool,
}

impl PromptEdit {
    pub fn is_empty(&self) -> bool {
        self.inserted.is_none()
            && self.removed.is_none()
            && self.recalled.is_none()
            && !self.caret_moved
    }

    fn inserted(text: String) -> Self {
        Self {
            inserted: Some(text),
            ..Self::default()
        }
    }

    fn removed(text: String) -> Self {
        Self {
            removed: Some(text),
            ..Self::default()
        }
    }

    fn recalled(text: String) -> Self {
        Self {
            recalled: Some(text),
            ..Self::default()
        }
    }

    fn moved() -> Self {
        Self {
            caret_moved: true,
            ..Self::default()
        }
    }
}

/// One open prompt (ADR-0034 §2.5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptState {
    pub id: PromptId,
    pub kind: PromptKind,
    pub buf: String,
    /// Scalar index of the caret, `0..=buf.chars().count()`.
    pub caret: usize,
    pub history: HistoryCursor,
    pub phase: PromptPhase,
    next_req: u64,
}

impl PromptState {
    pub fn new(id: PromptId, kind: PromptKind, history: &[String]) -> Self {
        Self {
            id,
            kind,
            buf: String::new(),
            caret: 0,
            history: HistoryCursor::new(history.to_vec()),
            phase: PromptPhase::Editing,
            next_req: 0,
        }
    }

    pub fn editing(&self) -> bool {
        self.phase == PromptPhase::Editing
    }

    fn editing_mut(&mut self) -> bool {
        matches!(self.phase, PromptPhase::Editing)
    }

    fn chars(&self) -> Vec<char> {
        self.buf.chars().collect()
    }

    fn byte_at(&self, scalar: usize) -> usize {
        self.buf
            .char_indices()
            .nth(scalar)
            .map_or(self.buf.len(), |(at, _)| at)
    }

    /// Replace `start..end` scalar range with `with` and put the caret after it.
    fn splice(&mut self, start: usize, end: usize, with: &str) -> String {
        let a = self.byte_at(start);
        let b = self.byte_at(end);
        let removed = self.buf.get(a..b).unwrap_or_default().to_owned();
        let mut next = String::with_capacity(self.buf.len() - removed.len() + with.len());
        next.push_str(self.buf.get(..a).unwrap_or_default());
        next.push_str(with);
        next.push_str(self.buf.get(b..).unwrap_or_default());
        self.buf = next;
        self.caret = start + with.chars().count();
        removed
    }

    /// Insert one printable scalar at the caret.
    pub fn insert_char(&mut self, c: char) -> PromptEdit {
        if !self.editing_mut() || c.is_control() {
            return PromptEdit::default();
        }
        let at = self.caret;
        let _ = self.splice(at, at, &c.to_string());
        PromptEdit::inserted(c.to_string())
    }

    pub fn cursor_left(&mut self) -> PromptEdit {
        if !self.editing_mut() || self.caret == 0 {
            return PromptEdit::default();
        }
        let chars = self.chars();
        let range = gorca_text::seg::char_range(&chars, self.caret - 1);
        self.caret = range.start;
        PromptEdit::moved()
    }

    pub fn cursor_right(&mut self) -> PromptEdit {
        if !self.editing_mut() {
            return PromptEdit::default();
        }
        let chars = self.chars();
        if self.caret >= chars.len() {
            return PromptEdit::default();
        }
        let range = gorca_text::seg::char_range(&chars, self.caret);
        self.caret = range.end;
        PromptEdit::moved()
    }

    pub fn cursor_home(&mut self) -> PromptEdit {
        if !self.editing_mut() || self.caret == 0 {
            return PromptEdit::default();
        }
        self.caret = 0;
        PromptEdit::moved()
    }

    pub fn cursor_end(&mut self) -> PromptEdit {
        if !self.editing_mut() {
            return PromptEdit::default();
        }
        let len = self.buf.chars().count();
        if self.caret == len {
            return PromptEdit::default();
        }
        self.caret = len;
        PromptEdit::moved()
    }

    /// Backspace deletes the grapheme before the caret.
    pub fn backspace(&mut self) -> PromptEdit {
        if !self.editing_mut() || self.caret == 0 {
            return PromptEdit::default();
        }
        let chars = self.chars();
        let range = gorca_text::seg::char_range(&chars, self.caret - 1);
        let removed = self.splice(range.start, self.caret, "");
        if removed.is_empty() {
            PromptEdit::default()
        } else {
            PromptEdit::removed(removed)
        }
    }

    /// Delete removes the grapheme at the caret.
    pub fn delete_char(&mut self) -> PromptEdit {
        if !self.editing_mut() {
            return PromptEdit::default();
        }
        let chars = self.chars();
        if self.caret >= chars.len() {
            return PromptEdit::default();
        }
        let range = gorca_text::seg::char_range(&chars, self.caret);
        let removed = self.splice(range.start, range.end, "");
        if removed.is_empty() {
            PromptEdit::default()
        } else {
            PromptEdit::removed(removed)
        }
    }

    /// Ctrl+Backspace: delete the word (and trailing spaces) before the caret.
    pub fn delete_word(&mut self) -> PromptEdit {
        if !self.editing_mut() || self.caret == 0 {
            return PromptEdit::default();
        }
        let chars = self.chars();
        let mut end = self.caret.min(chars.len());
        while end > 0 && chars.get(end - 1).is_some_and(|c| c.is_whitespace()) {
            end -= 1;
        }
        let start = if end == 0 {
            0
        } else {
            gorca_text::seg::word_range(&chars, end - 1).start
        };
        let removed = self.splice(start, self.caret, "");
        if removed.is_empty() {
            PromptEdit::default()
        } else {
            PromptEdit::removed(removed)
        }
    }

    /// Ctrl+U: clear the whole prompt line.
    pub fn clear_line(&mut self) -> PromptEdit {
        if !self.editing_mut() || self.buf.is_empty() {
            return PromptEdit::default();
        }
        let removed = self.splice(0, self.buf.chars().count(), "");
        self.caret = 0;
        if removed.is_empty() {
            PromptEdit::default()
        } else {
            PromptEdit::removed(removed)
        }
    }

    /// Up: recall the previous history entry; the recalled line is spoken in full.
    pub fn history_prev(&mut self) -> PromptEdit {
        if !self.editing_mut() {
            return PromptEdit::default();
        }
        match self.history.older(&self.buf) {
            Some(line) => {
                self.buf.clone_from(&line);
                self.caret = line.chars().count();
                PromptEdit::recalled(line)
            }
            None => PromptEdit::default(),
        }
    }

    /// Down: move to the newer history entry or restore the draft.
    pub fn history_next(&mut self) -> PromptEdit {
        if !self.editing_mut() {
            return PromptEdit::default();
        }
        match self.history.newer(&self.buf) {
            Some(line) => {
                self.buf.clone_from(&line);
                self.caret = line.chars().count();
                PromptEdit::recalled(line)
            }
            None => PromptEdit::default(),
        }
    }

    /// Submit a non-empty line. An empty or whitespace-only line is ignored and the prompt stays
    /// open. Returns the query the Reader hands to the find provider.
    pub fn submit(&mut self) -> Option<String> {
        if !self.editing_mut() || self.buf.trim().is_empty() {
            return None;
        }
        let query = self.buf.clone();
        self.history.record(&query);
        self.next_req = self.next_req.saturating_add(1);
        self.phase = PromptPhase::Submitted { req: self.next_req };
        Some(query)
    }

    /// Escape: discard the draft and close.
    pub fn cancel(&mut self) {
        if self.editing_mut() {
            self.phase = PromptPhase::Closing;
        }
    }
}

/// The title of a prompt kind (catalog).
pub fn prompt_title(kind: PromptKind) -> M {
    match kind {
        PromptKind::Find => M::PromptFindTitle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt() -> PromptState {
        PromptState::new(
            PromptId(1),
            PromptKind::Find,
            &["old".to_owned(), "new".to_owned()],
        )
    }

    fn type_str(p: &mut PromptState, text: &str) {
        for c in text.chars() {
            let _ = p.insert_char(c);
        }
    }

    #[test]
    fn insertion_and_grapheme_moves_keep_the_submitted_scalar_buffer() {
        let mut p = prompt();
        type_str(&mut p, "a");
        let _ = p.insert_char('e');
        let _ = p.insert_char(char::from_u32(0x301).unwrap_or('?'));
        type_str(&mut p, "z");
        assert_eq!(p.buf, "ae\u{301}z");
        assert_eq!(p.caret, 4);
        let e = p.cursor_left();
        assert!(e.caret_moved);
        assert_eq!(p.caret, 3, "z is one scalar");
        let _ = p.cursor_left();
        assert_eq!(p.caret, 1, "the decomposed e is one grapheme");
        let e = p.delete_char();
        assert_eq!(e.removed.as_deref(), Some("e\u{301}"));
        assert_eq!(p.buf, "az");
        assert_eq!(p.caret, 1);
        let e = p.backspace();
        assert_eq!(e.removed.as_deref(), Some("a"));
        assert_eq!(p.buf, "z");
        assert_eq!(p.caret, 0);
    }

    #[test]
    fn word_delete_and_clear_line() {
        let mut p = prompt();
        type_str(&mut p, "hello world");
        let e = p.delete_word();
        assert_eq!(e.removed.as_deref(), Some("world"));
        assert_eq!(p.buf, "hello ");
        assert_eq!(p.caret, 6);
        let e = p.delete_word();
        assert_eq!(e.removed.as_deref(), Some("hello "));
        assert_eq!(p.buf, "");
        type_str(&mut p, "abc");
        let e = p.clear_line();
        assert_eq!(e.removed.as_deref(), Some("abc"));
        assert_eq!(p.buf, "");
        assert_eq!(p.caret, 0);
    }

    #[test]
    fn history_recall_saves_and_restores_the_draft() {
        let mut p = prompt();
        type_str(&mut p, "draft");
        let e = p.history_prev();
        assert_eq!(e.recalled.as_deref(), Some("new"));
        assert_eq!(p.buf, "new");
        assert_eq!(p.caret, 3);
        let e = p.history_prev();
        assert_eq!(e.recalled.as_deref(), Some("old"));
        assert!(p.history_prev().is_empty(), "oldest edge");
        let e = p.history_next();
        assert_eq!(e.recalled.as_deref(), Some("new"));
        let e = p.history_next();
        assert_eq!(e.recalled.as_deref(), Some("draft"));
        assert_eq!(p.buf, "draft");
        assert!(p.history_next().is_empty());
    }

    #[test]
    fn empty_submit_is_ignored_and_submit_records_one_history_entry() {
        let mut p = prompt();
        assert!(p.submit().is_none());
        type_str(&mut p, "   ");
        assert!(p.submit().is_none());
        assert!(p.editing());
        let _ = p.clear_line();
        type_str(&mut p, "find me");
        assert_eq!(p.submit().as_deref(), Some("find me"));
        assert!(matches!(p.phase, PromptPhase::Submitted { req: 1 }));
        assert!(!p.editing());
        assert!(p.insert_char('x').is_empty());
        assert_eq!(
            p.history.entries.last().map(String::as_str),
            Some("find me")
        );
        // The same query twice is one entry.
        p.history.record("find me");
        assert_eq!(
            p.history
                .entries
                .iter()
                .filter(|e| e.as_str() == "find me")
                .count(),
            1
        );
    }

    #[test]
    fn history_is_capped_and_cancel_discards_the_draft() {
        let mut p = prompt();
        for i in 0..(PROMPT_HISTORY_CAP + 5) {
            p.history.record(&format!("q{i}"));
        }
        assert_eq!(p.history.entries.len(), PROMPT_HISTORY_CAP);
        assert!(p.history.entries.first().is_some_and(|e| e == "q5"));
        p.cancel();
        assert_eq!(p.phase, PromptPhase::Closing);
        assert!(p.insert_char('x').is_empty());
    }
}
