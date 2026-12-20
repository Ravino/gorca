// SPDX-License-Identifier: GPL-3.0-or-later
//! Copy projection (ADR-0034 S-2): the deterministic, secret-free text of a selected range of the
//! published `WebDoc`.
//!
//! The projection reads the selected part of the node contributions (never the raw flat text of a
//! secret node):
//! - blocks become lines, table rows one line with `\t` between cells;
//! - embedded newlines in a node's own text are kept;
//! - a generated control name is emitted only as the whole contribution of a marker node, never
//!   as a fragment;
//! - a secret node (and its breaks) is omitted and the result is marked `dropped_sensitive`;
//! - lines matching the X-11 secret-line rules are dropped and also mark `dropped_sensitive`.
//!
//! The function is pure and independent of speech, selection model or history.

use gorca_doc::web::{NodeFlags, WebDoc};
#[cfg(test)]
use gorca_model::DocNodeId;

use crate::clipboard::MAX_CLIP_BYTES;
use crate::find::{SECRET_STATE_LOOKBACK_LINES, SecretLines};
use crate::speakable;

/// The marker scalar that stands for a generated control name in the flat text.
const MARKER: char = '\u{FFFC}';

/// What a selected range projects to.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CopyProjection {
    /// The projected text (empty when there is nothing to copy or the result is too large).
    pub(crate) text: String,
    /// A selected node or a projected line was sensitive and was left out.
    pub(crate) dropped_sensitive: bool,
    /// The projected text would exceed [`MAX_CLIP_BYTES`]; `text` is empty.
    pub(crate) too_large: bool,
}

impl CopyProjection {
    /// The answer to a copy that produced no text:
    /// `Some(true)` → "nothing to copy" (sensitive content was left out),
    /// `Some(false)` → "no selection", `None` → there is text.
    pub(crate) fn empty_kind(&self) -> Option<bool> {
        if !self.text.is_empty() || self.too_large {
            None
        } else {
            Some(self.dropped_sensitive)
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Pending {
    None,
    Newline,
    Cell,
}

struct Projector {
    out: String,
    pending: Pending,
    line_has_content: bool,
    dropped_sensitive: bool,
    too_large: bool,
    /// Source document line of each line of `out` (until cleared on overflow).
    line_src: Vec<u32>,
    /// Index of the output line currently being written (`out` newlines seen).
    out_line: usize,
}

impl Projector {
    fn new() -> Self {
        Self {
            out: String::new(),
            pending: Pending::None,
            line_has_content: false,
            dropped_sensitive: false,
            too_large: false,
            line_src: Vec::new(),
            out_line: 0,
        }
    }

    /// Fail the projection once the output would exceed the clipboard cap.
    fn over(&mut self) -> bool {
        if self.out.len() > MAX_CLIP_BYTES {
            self.too_large = true;
            self.out.clear();
            true
        } else {
            false
        }
    }

    fn structural_newline(&mut self) {
        if self.too_large {
            return;
        }
        // A line break dominates a pending cell separator; repeats collapse.
        self.pending = Pending::Newline;
    }

    fn structural_cell(&mut self) {
        if self.too_large {
            return;
        }
        if self.pending == Pending::None {
            self.pending = Pending::Cell;
        }
    }

    /// Record the source document line of the output line currently being written.
    fn begin_line(&mut self, doc_line: u32) {
        while self.line_src.len() <= self.out_line {
            self.line_src.push(doc_line);
        }
    }

    fn flush_pending(&mut self) {
        match self.pending {
            Pending::None => {}
            Pending::Newline => {
                self.pending = Pending::None;
                if !self.out.is_empty() && !self.out.ends_with('\n') {
                    self.out.push('\n');
                    self.line_has_content = false;
                    self.out_line += 1;
                }
            }
            Pending::Cell => {
                self.pending = Pending::None;
                if self.line_has_content {
                    self.out.push('\t');
                }
            }
        }
    }

    /// A scalar of a node's own text (not a marker), from document line `doc_line`.
    fn own_char(&mut self, ch: char, doc_line: u32) {
        if self.too_large {
            return;
        }
        if ch == '\n' {
            // A hard break in the text is content: it discards a structural break waiting before
            // it and resets the line for cell separators.
            self.pending = Pending::None;
            self.begin_line(doc_line);
            self.out.push('\n');
            self.line_has_content = false;
            self.out_line += 1;
            self.over();
            return;
        }
        if ch == MARKER {
            // A fragment of a marker is never copied: only a whole marker contributes its name.
            return;
        }
        self.flush_pending();
        self.begin_line(doc_line);
        self.out.push(ch);
        self.line_has_content = true;
        self.over();
    }

    /// A marker node whose whole contribution is selected: its generated name is the text, on
    /// document line `doc_line`.
    fn marker_name(&mut self, name: &str, doc_line: u32) {
        if self.too_large {
            return;
        }
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        self.flush_pending();
        for ch in name.chars() {
            self.begin_line(doc_line);
            if ch == '\n' {
                self.out.push('\n');
                self.line_has_content = false;
                self.out_line += 1;
            } else {
                self.out.push(ch);
                self.line_has_content = true;
            }
            if self.over() {
                return;
            }
        }
    }
}

/// The structural scalar a node contributes ahead of its body: a line break, a cell gap or
/// nothing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Lead {
    None,
    Newline,
    Cell,
}

/// A contribution's scalar layout: the structural lead, the body text and the trailing break.
struct Layout<'a> {
    lead: Lead,
    after: bool,
    body: &'a str,
    marker: bool,
}

impl<'a> Layout<'a> {
    fn of(text: Option<&'a str>, flags: NodeFlags) -> Self {
        let hidden = flags.contains(NodeFlags::HIDDEN);
        let before = !hidden && flags.contains(NodeFlags::BREAK_BEFORE);
        let gap = !hidden && !before && flags.contains(NodeFlags::CELL_SEP);
        let lead = if before {
            Lead::Newline
        } else if gap {
            Lead::Cell
        } else {
            Lead::None
        };
        let after = !hidden && flags.contains(NodeFlags::BREAK_AFTER);
        let body = if hidden { "" } else { text.unwrap_or("") };
        let marker = body == "\u{FFFC}";
        Self {
            lead,
            after,
            body,
            marker,
        }
    }
}

/// Project the flat scalar range `[lo, hi)` of `d` for the clipboard.
pub(crate) fn project(d: &WebDoc, lo: u32, hi: u32) -> CopyProjection {
    let len = d.text_len();
    let lo = lo.min(len);
    let hi = hi.min(len);
    if lo >= hi {
        return CopyProjection::default();
    }
    let mut p = project_raw(d, lo, hi);
    if p.too_large {
        return CopyProjection {
            text: String::new(),
            dropped_sensitive: p.dropped_sensitive,
            too_large: true,
        };
    }
    // X-11: classify complete document lines, never projected fragments. A selection that starts
    // in the middle of `Password: hunter2` (or inside a PEM block, or after a prompt line) must
    // see the full line to keep the stateful filter honest. Seed the state from the document
    // lines before the selection, then classify every document line the selection touches; map
    // each output line back to its source document line and drop it when that line is secret.
    let start_line = d.line_of(lo);
    let end_line = d.line_of(hi.saturating_sub(1));
    let mut lines = SecretLines::default();
    seed_secret_lines(d, start_line, &mut lines);
    let mut secret_lines: Vec<bool> = Vec::with_capacity((end_line - start_line + 1) as usize);
    let mut fail_closed = false;
    for k in start_line..=end_line {
        let Some(ls) = d.line_start(k) else {
            break;
        };
        let (_, le) = d.line_range(ls);
        if let Some(text) = line_classification_text(d, ls, le) {
            secret_lines.push(classify_line(&mut lines, &text));
        } else {
            // A pathological line that cannot be classified within the cap: fail closed for
            // the bounded secret window rather than copying possibly prompted text.
            lines.force_secret_prefix();
            secret_lines.push(true);
            fail_closed = true;
        }
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut dropped_line = fail_closed;
    for (i, line) in p.out.split('\n').enumerate() {
        let secret = p
            .line_src
            .get(i)
            .and_then(|dl| dl.checked_sub(start_line))
            .and_then(|di| usize::try_from(di).ok())
            .and_then(|di| secret_lines.get(di).copied())
            .unwrap_or(false);
        if secret {
            dropped_line = true;
        } else {
            kept.push(line);
        }
    }
    if dropped_line {
        let joined = kept.join("\n");
        p.out = joined;
        p.dropped_sensitive = true;
    }
    CopyProjection {
        text: p.out,
        dropped_sensitive: p.dropped_sensitive,
        too_large: false,
    }
}

/// The raw projection of `[lo, hi)` without the X-11 line filter: structural layout, secret
/// nodes omitted (their own text never read) with their structural breaks preserved.
fn project_raw(d: &WebDoc, lo: u32, hi: u32) -> Projector {
    let len = d.text_len();
    let lo = lo.min(len);
    let hi = hi.min(len);
    let mut p = Projector::new();
    if lo >= hi {
        return p;
    }
    let Some((start, _)) = d.at_offset(lo) else {
        return p;
    };
    for id in d.preorder_from(start) {
        if p.too_large {
            break;
        }
        let Some(off) = d.offset_of(id) else { continue };
        if off >= hi {
            break;
        }
        let own = d.own_len(id).unwrap_or(0);
        if own == 0 {
            continue;
        }
        let end = off.saturating_add(own);
        let a = lo.max(off);
        let b = hi.min(end);
        if a >= b {
            continue;
        }
        if speakable::secret(d, id) {
            p.dropped_sensitive = true;
            // Never read the secret node's text; its structural breaks are plain flags and keep
            // the visible lines around it separated (a skipped secret field must not merge a
            // prompt line with the next line).
            let Some(v) = d.node(id) else { continue };
            let lay = Layout::of(None, v.flags);
            let la = a - off;
            let lb = b - off;
            let prefix = u32::from(lay.lead != Lead::None);
            let body_end = prefix.saturating_add(
                own.saturating_sub(prefix)
                    .saturating_sub(u32::from(lay.after)),
            );
            if la == 0 {
                match lay.lead {
                    Lead::None => {}
                    Lead::Newline => p.structural_newline(),
                    Lead::Cell => p.structural_cell(),
                }
            }
            if lay.after && la <= body_end && body_end < lb {
                p.structural_newline();
            }
            continue;
        }
        let Some(v) = d.node(id) else { continue };
        let lay = Layout::of(v.text, v.flags);
        let la = a - off;
        let lb = b - off;
        let prefix = u32::from(lay.lead != Lead::None);
        let body_len = own - prefix - u32::from(lay.after);
        if la == 0 {
            match lay.lead {
                Lead::None => {}
                Lead::Newline => p.structural_newline(),
                Lead::Cell => p.structural_cell(),
            }
        }
        let body_start = prefix;
        let body_end = body_start + body_len;
        let ba = la.max(body_start);
        let bb = lb.min(body_end);
        if ba < bb {
            let mut doc_line = d.line_of(off.saturating_add(body_start));
            if lay.marker {
                // The marker is one scalar, so any selection that covers it covers it whole.
                if let Some(name) = v.name {
                    p.marker_name(name, doc_line);
                }
            } else {
                for (i, ch) in lay.body.chars().enumerate() {
                    let idx = body_start + u32::try_from(i).unwrap_or(u32::MAX);
                    if idx >= bb {
                        break;
                    }
                    let ch_line = doc_line;
                    if ch == '\n' {
                        doc_line = doc_line.saturating_add(1);
                    }
                    if idx >= ba {
                        p.own_char(ch, ch_line);
                        if p.too_large {
                            break;
                        }
                    }
                }
            }
        }
        if lay.after && la <= body_end && body_end < lb {
            p.structural_newline();
        }
    }
    p
}

/// The visible text of document line `[ls, le)` as the X-11 filter sees it: secret node
/// contributions are replaced by one sentinel (their text is never read). `None` when the line
/// exceeds the clipboard cap; the caller fails closed.
fn line_classification_text(d: &WebDoc, ls: u32, le: u32) -> Option<String> {
    if ls >= le {
        return Some(String::new());
    }
    let Some((start, _)) = d.at_offset(ls) else {
        return Some(String::new());
    };
    let mut out = String::new();
    for id in d.preorder_from(start) {
        let Some(off) = d.offset_of(id) else { continue };
        if off >= le {
            break;
        }
        let own = d.own_len(id).unwrap_or(0);
        if own == 0 {
            continue;
        }
        let end = off.saturating_add(own);
        if end <= ls {
            continue;
        }
        let a = ls.max(off);
        let b = le.min(end);
        if a >= b {
            continue;
        }
        let Some(v) = d.node(id) else { continue };
        let lay = Layout::of(v.text, v.flags);
        let la = a - off;
        let lb = b - off;
        let prefix = u32::from(lay.lead != Lead::None);
        let body_len = own - prefix - u32::from(lay.after);
        let body_start = prefix;
        let ba = la.max(body_start);
        let bb = lb.min(body_start + body_len);
        if ba >= bb {
            continue;
        }
        if speakable::secret(d, id) {
            if out.len() >= MAX_CLIP_BYTES {
                return None;
            }
            out.push('\0');
        } else if lay.marker {
            if let Some(name) = v.name {
                let trimmed = name.trim();
                if out.len().saturating_add(trimmed.len()) > MAX_CLIP_BYTES {
                    return None;
                }
                out.push_str(trimmed);
            }
        } else {
            for (i, ch) in lay.body.chars().enumerate() {
                let idx = body_start + u32::try_from(i).unwrap_or(u32::MAX);
                if idx >= bb {
                    break;
                }
                if idx >= ba {
                    // Check before appending: one pathological node is refused at the cap
                    // instead of being materialised in full first (review L-R3-1).
                    if out.len() >= MAX_CLIP_BYTES {
                        return None;
                    }
                    out.push(ch);
                }
            }
        }
    }
    Some(out)
}

/// Classify one complete document line. A line with a secret node is tested on its visible prefix
/// (an inline prompt keeps its prompt state and the whole line is secret) and otherwise with the
/// secret contribution masked, matching the find index.
fn classify_line(lines: &mut SecretLines, text: &str) -> bool {
    if text.contains('\0') {
        let prefix = text.split('\0').next().unwrap_or("");
        if crate::terminal::is_secret_prompt(prefix) {
            let _ = lines.is_secret(prefix);
            return true;
        }
        let classified: String = text
            .chars()
            .map(|c| if c == '\0' { 'x' } else { c })
            .collect();
        lines.is_secret(&classified)
    } else {
        lines.is_secret(text)
    }
}

/// Seed the X-11 line filter with the complete document lines in the bounded window before the
/// selection line. The state is stateful and bounded: a PEM block lasts at most 200 lines and a
/// prompt 3, so replaying the window ending at the line before `start_line` yields the same
/// state as replaying the document from its start.
fn seed_secret_lines(d: &WebDoc, start_line: u32, lines: &mut SecretLines) {
    let window_line = start_line.saturating_sub(SECRET_STATE_LOOKBACK_LINES);
    for k in window_line..start_line {
        let Some(ls) = d.line_start(k) else {
            return;
        };
        let (_, le) = d.line_range(ls);
        if let Some(text) = line_classification_text(d, ls, le) {
            let _ = classify_line(lines, &text);
        } else {
            lines.force_secret_prefix();
            return;
        }
    }
}

/// Is `id` a node whose own contribution is a whole control marker? Used by tests and review copy.
#[cfg(test)]
fn is_marker(d: &WebDoc, id: DocNodeId) -> bool {
    d.node(id).is_some_and(|v| v.text == Some("\u{FFFC}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use gorca_doc::web::{DocOp, NodeData, NodeFlags, NodeSpec, SubtreeSpec, WebDoc};
    use gorca_model::sem::{SemEntry, SemFlags, SemRole};
    use gorca_model::testing::sem_role;
    use std::sync::Arc;

    fn blk() -> NodeFlags {
        NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE
    }

    fn leaf(role: SemRole) -> NodeSpec {
        NodeSpec::new(role)
    }

    fn text(t: &str) -> SubtreeSpec {
        SubtreeSpec::leaf(NodeSpec::new(SemRole::StaticText).text(t))
    }

    fn doc(root: SubtreeSpec) -> WebDoc {
        let mut d = WebDoc::new(1);
        d.apply(&DocOp::InsertSubtree {
            parent: None,
            before: None,
            subtree: Arc::new(root),
        })
        .expect("insert");
        d
    }

    fn full(d: &WebDoc) -> String {
        project(d, 0, d.text_len()).text
    }

    fn p_of(text: &str) -> SubtreeSpec {
        SubtreeSpec::with_children(leaf(SemRole::Paragraph).flags(blk()), vec![text_leaf(text)])
    }

    fn text_leaf(t: &str) -> SubtreeSpec {
        text(t)
    }

    /// A node carrying the shared X-5 secret mark.
    fn secret_node(role: SemRole, text_value: Option<&str>) -> NodeSpec {
        let mut e = SemEntry::default();
        e.sem.role = role;
        e.sem.flags |= SemFlags::SECRET;
        let mut n = leaf(role).data(Arc::new(NodeData {
            sem: Some(Arc::new(e)),
            ..NodeData::default()
        }));
        if let Some(t) = text_value {
            n = n.text(t);
        }
        n
    }

    fn offsets_of(flat: &str, needle: &str) -> (u32, u32) {
        let start = u32::try_from(flat.find(needle).expect("needle")).expect("offset");
        let len = u32::try_from(needle.chars().count().max(1)).expect("len");
        (start, start + len)
    }

    #[test]
    fn blocks_become_lines_and_links_flatten() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![
                p_of("First line"),
                SubtreeSpec::with_children(
                    leaf(SemRole::Paragraph).flags(blk()),
                    vec![
                        text("Go to "),
                        SubtreeSpec::with_children(leaf(SemRole::Link), vec![text("docs")]),
                        text(" now"),
                    ],
                ),
            ],
        ));
        let p = project(&d, 0, d.text_len());
        assert_eq!(p.text, "First line\nGo to docs now");
        assert!(!p.dropped_sensitive);
        assert!(!p.too_large);
    }

    #[test]
    fn table_cells_are_tab_separated_and_rows_newline_separated() {
        let row = |cells: &[&str]| {
            let mut c = Vec::new();
            for (i, t) in cells.iter().enumerate() {
                let mut cell = leaf(SemRole::Cell);
                if i > 0 {
                    cell = cell.flags(NodeFlags::CELL_SEP);
                }
                c.push(SubtreeSpec::with_children(cell, vec![text(t)]));
            }
            SubtreeSpec::with_children(leaf(SemRole::Row).flags(blk()), c)
        };
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![SubtreeSpec::with_children(
                leaf(SemRole::Table).flags(blk()),
                vec![row(&["A", "B", "C"]), row(&["1", "2", "3"])],
            )],
        ));
        assert_eq!(full(&d), "A\tB\tC\n1\t2\t3");
    }

    #[test]
    fn embedded_newlines_are_kept_and_leading_or_trailing_breaks_are_not() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![p_of("one\ntwo\n")],
        ));
        assert_eq!(full(&d), "one\ntwo\n");
        // Selecting a middle line keeps its surrounding embedded newlines unknown outside the
        // range: only the selected scalars are copied.
        let text = d.text_in(0, d.text_len());
        let off = u32::try_from(text.find("one").unwrap()).unwrap();
        let p = project(&d, off, off + 3);
        assert_eq!(p.text, "one");
    }

    #[test]
    fn structural_breaks_inside_a_selection_are_kept_and_duplicates_collapse() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![p_of("A"), p_of(""), p_of("B")],
        ));
        // The empty middle block contributes only a break; two consecutive breaks collapse.
        assert_eq!(full(&d), "A\nB");
    }

    #[test]
    fn markers_emit_the_generated_name_only_when_selected_whole() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![SubtreeSpec::with_children(
                leaf(SemRole::Paragraph).flags(blk()),
                vec![
                    text("Press "),
                    SubtreeSpec::leaf(
                        leaf(sem_role(gorca_model::Role::Button))
                            .flags(NodeFlags::NONE)
                            .text("\u{FFFC}")
                            .name("Save"),
                    ),
                    text(" now"),
                ],
            )],
        ));
        assert_eq!(full(&d), "Press Save now");
        let flat = d.text_in(0, d.text_len());
        let marker_off = u32::try_from(flat.find('\u{FFFC}').unwrap()).unwrap();
        let p = project(&d, marker_off, marker_off + 1);
        assert_eq!(p.text, "Save");
        // Selecting text next to the marker but not the marker skips the name.
        let p = project(&d, marker_off - 2, marker_off - 1);
        assert_eq!(p.text, "s");
    }

    #[test]
    fn a_nameless_marker_contributes_nothing_and_never_leaks_the_marker_scalar() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![SubtreeSpec::with_children(
                leaf(SemRole::Paragraph).flags(blk()),
                vec![
                    text("A"),
                    SubtreeSpec::leaf(leaf(sem_role(gorca_model::Role::CheckBox)).text("\u{FFFC}")),
                    text("B"),
                ],
            )],
        ));
        let p = project(&d, 0, d.text_len());
        assert_eq!(p.text, "AB");
        assert!(!p.text.contains('\u{FFFC}'));
    }

    #[test]
    fn a_secret_node_is_omitted_with_its_breaks_and_marks_the_projection() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![
                p_of("before "),
                SubtreeSpec::leaf(
                    leaf(SemRole::PasswordBox)
                        .flags(NodeFlags::BLOCK | NodeFlags::BREAK_BEFORE | NodeFlags::BREAK_AFTER)
                        .text("hunter2"),
                ),
                p_of("after"),
            ],
        ));
        let p = project(&d, 0, d.text_len());
        assert!(!p.text.contains("hunter2"), "{}", p.text);
        assert!(p.dropped_sensitive);
        assert_eq!(p.text, "before \nafter");
        // Selecting only the secret node: nothing to copy, flagged sensitive.
        let flat = d.text_in(0, d.text_len());
        let secret_off = u32::try_from(flat.find("hunter2").unwrap()).unwrap();
        let p = project(&d, secret_off, secret_off + 7);
        assert_eq!(p.text, "");
        assert!(p.dropped_sensitive);
        assert_eq!(p.empty_kind(), Some(true));
    }

    #[test]
    fn x11_secret_shaped_lines_are_dropped_from_the_projection() {
        let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let body = format!("ordinary line\n{token}\nredacted 1\nredacted 2\nredacted 3\nlast line");
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![p_of(&body)],
        ));
        let p = project(&d, 0, d.text_len());
        assert!(!p.text.contains(token), "{}", p.text);
        assert!(p.dropped_sensitive);
        assert_eq!(p.text, "ordinary line\nlast line");
    }

    #[test]
    fn an_empty_or_collapsed_range_projects_nothing_and_never_marks_sensitive() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![p_of("hello")],
        ));
        for (a, b) in [(0, 0), (5, 5), (9, 2), (999, 1000)] {
            let p = project(&d, a, b);
            assert_eq!(p.text, "");
            assert!(!p.dropped_sensitive);
            assert_eq!(p.empty_kind(), Some(false));
        }
    }

    #[test]
    fn projection_is_deterministic() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![
                p_of("Alpha"),
                p_of("Beta"),
                SubtreeSpec::leaf(
                    leaf(sem_role(gorca_model::Role::Image))
                        .flags(blk())
                        .text("\u{FFFC}")
                        .name("logo"),
                ),
            ],
        ));
        let first = project(&d, 0, d.text_len());
        for _ in 0..10 {
            assert_eq!(project(&d, 0, d.text_len()), first);
        }
        assert!(is_marker(&d, d.preorder().last().unwrap()));
    }

    #[test]
    fn an_oversized_projection_is_refused_not_truncated() {
        let big = "x".repeat(MAX_CLIP_BYTES + 1);
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![p_of(&big)],
        ));
        let p = project(&d, 0, d.text_len());
        assert!(p.too_large);
        assert!(p.text.is_empty());
        assert_eq!(p.empty_kind(), None);
    }

    #[test]
    fn one_oversized_marker_name_is_refused_at_the_cap() {
        let big = "m".repeat(MAX_CLIP_BYTES + 1);
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![SubtreeSpec::leaf(
                leaf(sem_role(gorca_model::Role::Image))
                    .flags(NodeFlags::NONE)
                    .text("\u{FFFC}")
                    .name(&big),
            )],
        ));
        // The classification pass refuses the single oversized node before materialising it.
        assert!(line_classification_text(&d, 0, d.text_len()).is_none());
        let p = project(&d, 0, d.text_len());
        assert!(p.too_large);
        assert!(p.text.is_empty());
        assert_eq!(p.empty_kind(), None);
    }

    #[test]
    fn a_deeply_nested_secret_subtree_is_never_copied() {
        let field = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox),
            vec![text("deep-copy-canary")],
        );
        let mut nested = field;
        for _ in 0..70 {
            nested = SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), vec![nested]);
        }
        let d = doc(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![nested, p_of("visible copy")],
        ));
        let p = project(&d, 0, d.text_len());
        assert!(!p.text.contains("canary"), "{}", p.text);
        assert!(p.dropped_sensitive);
        assert!(p.text.contains("visible copy"), "{}", p.text);
    }

    #[test]
    fn an_inline_secret_field_keeps_the_prompt_line_and_drops_the_answer_line() {
        let secret = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox),
            vec![SubtreeSpec::leaf(
                NodeSpec::new(SemRole::StaticText)
                    .flags(NodeFlags::BREAK_AFTER)
                    .text("hunter2-secret"),
            )],
        );
        let d = doc(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![text("Enter PIN:"), secret, text("hunter2")],
        ));
        let p = project(&d, 0, d.text_len());
        assert!(!p.text.contains("hunter2"), "{}", p.text);
        assert_eq!(p.text, "");
        assert!(p.dropped_sensitive);
        assert_eq!(p.empty_kind(), Some(true));
    }

    #[test]
    fn a_selection_after_a_prompt_keeps_the_prompt_state_from_preceding_lines() {
        let d = doc(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                p_of("Password:"),
                p_of("line-one-secret"),
                p_of("line-two-secret"),
                p_of("line-three-secret"),
                p_of("visible-four"),
            ],
        ));
        let flat = d.text_in(0, d.text_len());
        let at = |needle: &str| -> (u32, u32) {
            let start = u32::try_from(flat.find(needle).expect("needle")).expect("offset");
            (
                start,
                start + u32::try_from(needle.chars().count().max(1)).expect("len"),
            )
        };
        let (lo1, hi1) = at("line-one-secret");
        let p = project(&d, lo1, hi1);
        assert_eq!(p.text, "", "the line right after the prompt is secret");
        assert!(p.dropped_sensitive);

        // The fourth line after the prompt is visible again (the prompt state is bounded).
        let (lo4, hi4) = at("visible-four");
        let p = project(&d, lo4, hi4);
        assert_eq!(p.text, "visible-four");
        assert!(!p.dropped_sensitive);
    }

    #[test]
    fn partial_line_selection_of_a_prompt_answer_is_dropped() {
        // MF-R2-2: a selection that starts inside the answer line sees the full document line
        // `Password: hunter2`, not the projected fragment `hunter2`.
        for line in ["Password: hunter2", "Enter the password: hunter2"] {
            let d = doc(SubtreeSpec::with_children(
                leaf(SemRole::DocumentWeb),
                vec![p_of(line), p_of("visible")],
            ));
            let flat = d.text_in(0, d.text_len());
            let (lo, hi) = offsets_of(&flat, "hunter2");
            let p = project(&d, lo, hi);
            assert!(
                !p.text.contains("hunter2"),
                "{line:?}: partial answer leaked: {:?}",
                p.text
            );
            assert!(p.dropped_sensitive, "{line:?}");
            assert_eq!(p.empty_kind(), Some(true), "{line:?}");

            // A suffix of the prompt line itself is secret too.
            let (lo, hi) = offsets_of(&flat, "word:");
            let p = project(&d, lo, hi);
            assert!(
                p.text.is_empty(),
                "{line:?}: prompt suffix leaked: {:?}",
                p.text
            );
            assert!(p.dropped_sensitive, "{line:?}");
        }
    }

    #[test]
    fn partial_line_selection_inside_a_pem_block_is_dropped() {
        let d = doc(SubtreeSpec::with_children(
            leaf(SemRole::DocumentWeb),
            vec![
                p_of("-----BEGIN PRIVATE KEY-----"),
                p_of("MIIEowIBAAKCAQEApartial"),
                p_of("hunter2-pem-canary"),
                p_of("-----END PRIVATE KEY-----"),
                p_of("visible after"),
            ],
        ));
        let flat = d.text_in(0, d.text_len());
        // Starting inside the header line, selecting only its suffix.
        let (lo, hi) = offsets_of(&flat, "PRIVATE KEY-----");
        let p = project(&d, lo, hi);
        assert!(!p.text.contains("PRIVATE"), "{:?}", p.text);
        assert!(p.dropped_sensitive);

        // Starting inside an interior PEM line and crossing into the next one.
        let (lo, _) = offsets_of(&flat, "partial");
        let (_, hi) = offsets_of(&flat, "hunter2-pem-canary");
        let p = project(&d, lo, hi);
        assert!(!p.text.contains("partial"), "{:?}", p.text);
        assert!(!p.text.contains("hunter2"), "{:?}", p.text);
        assert!(p.dropped_sensitive);

        // Visibility resumes after the end marker.
        let (lo, hi) = offsets_of(&flat, "visible after");
        let p = project(&d, lo, hi);
        assert_eq!(p.text, "visible after");
        assert!(!p.dropped_sensitive);
    }

    #[test]
    fn partial_line_selection_with_an_inline_secret_field_keeps_the_prompt_context() {
        let secret = SubtreeSpec::with_children(
            NodeSpec::new(SemRole::PasswordBox),
            vec![text("field-secret")],
        );
        let d = doc(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![text("Enter PIN:"), secret.clone(), text("hunter2-inline")],
        ));
        let flat = d.text_in(0, d.text_len());
        let (lo, hi) = offsets_of(&flat, "hunter2-inline");
        let p = project(&d, lo, hi);
        assert!(!p.text.contains("hunter2"), "{:?}", p.text);
        assert!(p.dropped_sensitive);
        assert_eq!(p.empty_kind(), Some(true));

        // Selecting only the visible suffix after a secret node that still shares a prompt line
        // must not copy it either.
        let d = doc(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                text("Password:"),
                secret,
                text("hunter2-inline"),
                text("\nvisible-next"),
            ],
        ));
        let flat = d.text_in(0, d.text_len());
        let (lo, hi) = offsets_of(&flat, "hunter2-inline");
        let p = project(&d, lo, hi);
        assert!(!p.text.contains("hunter2"), "{:?}", p.text);
        assert!(p.dropped_sensitive);
    }

    #[test]
    fn partial_selection_across_prompt_lines_keeps_only_the_visible_tail() {
        let d = doc(SubtreeSpec::with_children(
            NodeSpec::new(SemRole::DocumentWeb),
            vec![
                p_of("Password:"),
                p_of("answer-one"),
                p_of("answer-two"),
                p_of("answer-three"),
                p_of("visible-four"),
            ],
        ));
        let flat = d.text_in(0, d.text_len());
        let (lo, _) = offsets_of(&flat, "one");
        let (_, hi) = offsets_of(&flat, "visible-four");
        let p = project(&d, lo, hi);
        assert!(!p.text.contains("one"), "{:?}", p.text);
        assert!(!p.text.contains("answer-two"), "{:?}", p.text);
        assert!(p.text.contains("visible-four"), "{:?}", p.text);
        assert!(p.dropped_sensitive);
        assert_eq!(p.text.trim(), "visible-four");
    }

    #[test]
    fn x5_sensitive_app_and_deep_secret_nodes_are_never_copied_from_partial_selections() {
        for depth in [70usize, 512] {
            // An X-5 application: every node of the subtree carries the shared secret mark.
            let mut nested =
                SubtreeSpec::leaf(secret_node(SemRole::StaticText, Some("x5-copy-canary")));
            for _ in 0..depth {
                nested =
                    SubtreeSpec::with_children(secret_node(SemRole::Generic, None), vec![nested]);
            }
            let d = doc(SubtreeSpec::with_children(
                secret_node(SemRole::DocumentWeb, Some("Vault")),
                vec![nested, p_of("visible copy")],
            ));
            let flat = d.text_in(0, d.text_len());
            let (lo, hi) = offsets_of(&flat, "x5-copy-canary");
            let p = project(&d, lo, hi);
            assert!(!p.text.contains("canary"), "depth {depth}: {:?}", p.text);
            assert!(p.dropped_sensitive);

            // X-6: a deep modal dialog subtree is omitted as well.
            let field = SubtreeSpec::with_children(
                NodeSpec::new(SemRole::PasswordBox),
                vec![text("x6-copy-canary")],
            );
            let mut nested = field;
            for _ in 0..depth {
                nested = SubtreeSpec::with_children(NodeSpec::new(SemRole::Generic), vec![nested]);
            }
            let d = doc(SubtreeSpec::with_children(
                NodeSpec::new(SemRole::DocumentWeb),
                vec![nested, p_of("visible copy")],
            ));
            let flat = d.text_in(0, d.text_len());
            let (lo, hi) = offsets_of(&flat, "x6-copy-canary");
            let p = project(&d, lo, hi);
            assert!(!p.text.contains("canary"), "depth {depth}: {:?}", p.text);
            assert!(p.dropped_sensitive);
        }
    }
}
