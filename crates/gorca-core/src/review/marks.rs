// SPDX-License-Identifier: GPL-3.0-or-later
//! Copy marks and range projection over review sources (ADR-0035 2.8).
//!
//! A [`CopyMark`] is an anchor only: it never holds text, is never logged, and dies with its
//! application or surface. Copying a range goes through the same projection rules as browse copy
//! (ADR-0021/ADR-0034): block boundaries become newlines, secret nodes and X-11 secret lines are
//! dropped, and an empty result never reaches the clipboard sink.

use gorca_model::{AppId, Lookup, NodeKey};

use super::cursor::{FlatPos, ModelId, hash_line};
use super::document::DocModel;
use super::flat::pos_at;
use super::model::{LineModel, ZoneTarget};
use super::text::TextModel;
use crate::clipboard::MAX_CLIP_BYTES;
use crate::directory::MirrorDirectory;
use crate::find::SecretLines;

/// The start mark at the review cursor (ADR-0035 2.8): an anchor in memory only.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct CopyMark {
    /// The surface the mark belongs to (another window is refused).
    pub surface: NodeKey,
    pub app: AppId,
    pub target: ZoneTarget,
    /// Source-specific position: scalar offset in the zone for Screen, document flat offset for
    /// Document, node text offset for Object.
    pub offset: u32,
    pub line_hash: u64,
    pub model: Option<ModelId>,
    /// Zero-based column inside the marked line, kept for hash re-anchoring.
    pub column: u32,
}

/// What a selected range projects to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MarkText {
    Text(String),
    /// Nothing visible was in range (secret content dropped or an empty selection).
    Empty,
    TooLarge,
}

impl MarkText {
    fn push_out(out: &mut String, piece: &str) -> Result<(), ()> {
        if out.len().saturating_add(piece.len()) > MAX_CLIP_BYTES {
            return Err(());
        }
        out.push_str(piece);
        Ok(())
    }
}

/// Whether a native zone target is a sensitive or secret node (never copied).
fn target_secret(dir: &MirrorDirectory, target: &ZoneTarget) -> bool {
    let ZoneTarget::Node(k) = target else {
        return false;
    };
    match dir.view(*k) {
        Lookup::Hit(v) => {
            let entry = super::super::present::entry_of(&v.snap);
            v.snap.is_sensitive() || crate::present::node::is_secret(&entry, &v.snap)
        }
        Lookup::Miss | Lookup::Gone => true,
    }
}

/// Project the inclusive reading-order range between `a` and `b` in a fixed line model
/// (Geometry or Terminal) to secret-free text. A terminal model carries the X-11 rows
/// classified across screen updates (`LineModel::secret_lines`), so a prompt or PEM header
/// that scrolled off the top still drops its continuation rows; other models classify from
/// the top of the model.
pub(crate) fn project_screen(
    model: &LineModel,
    a: &FlatPos,
    b: &FlatPos,
    dir: &MirrorDirectory,
) -> MarkText {
    let ord = |p: &FlatPos| (p.line, p.zone, p.offset);
    let (start, end) = if ord(a) <= ord(b) { (a, b) } else { (b, a) };
    let last_line = u32::try_from(model.lines.len().saturating_sub(1)).unwrap_or(0);
    let end_line = end.line.min(last_line);
    if model.lines.is_empty() || start.line > end_line {
        return MarkText::Empty;
    }
    // X-11 secret lines: a terminal model carries the lookback classification; other models
    // classify from the top so an earlier prompt or PEM block is respected.
    let count = usize::try_from(end_line).unwrap_or(0) + 1;
    let secret_line: Vec<bool> = if let Some(flags) = &model.secret_lines {
        (0..count)
            .map(|i| flags.get(i).copied().unwrap_or(true))
            .collect()
    } else {
        let mut filter = SecretLines::default();
        model
            .lines
            .iter()
            .take(count)
            .map(|line| filter.is_secret(&line.text))
            .collect()
    };
    let mut out = String::new();
    for line in start.line..=end_line {
        if secret_line.get(line as usize).copied().unwrap_or(false) {
            continue;
        }
        let zones = model.line_zones(line as usize);
        if zones.is_empty() {
            continue;
        }
        let zlo = if line == start.line {
            usize::from(start.zone)
        } else {
            0
        };
        let zhi = if line == end.line {
            usize::from(end.zone).min(zones.len() - 1)
        } else {
            zones.len() - 1
        };
        if zlo > zhi {
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        for (zi, z) in zones.iter().enumerate().take(zhi + 1).skip(zlo) {
            if target_secret(dir, &z.node) {
                continue;
            }
            let chars: Vec<char> = z.text.chars().collect();
            if chars.is_empty() {
                continue;
            }
            let lo = if line == start.line && zi == zlo {
                start.offset as usize
            } else {
                0
            };
            let hi = if line == end.line && zi == zhi {
                end.offset as usize
            } else {
                chars.len() - 1
            };
            if lo > hi || lo >= chars.len() {
                continue;
            }
            let hi = hi.min(chars.len() - 1);
            parts.push(chars[lo..=hi].iter().collect());
        }
        if parts.is_empty() {
            continue;
        }
        let line_text = parts.join(" ");
        if !out.is_empty() && MarkText::push_out(&mut out, "\n").is_err() {
            return MarkText::TooLarge;
        }
        if MarkText::push_out(&mut out, &line_text).is_err() {
            return MarkText::TooLarge;
        }
    }
    if out.is_empty() {
        MarkText::Empty
    } else {
        MarkText::Text(out)
    }
}

/// Project the document scalar range `[lo, hi)` over the live document snapshot, using the same
/// secret and X-11 rules as browse copy (ADR-0034 S-2).
pub(crate) fn project_doc(model: &DocModel, lo: u32, hi: u32) -> MarkText {
    let p = model.with_doc(|d| {
        let total = d.text_len();
        let a = lo.min(total);
        let b = hi.min(total);
        if a >= b {
            return super::super::browse::copy::CopyProjection::default();
        }
        super::super::browse::copy::project(d, a, b)
    });
    if p.too_large {
        MarkText::TooLarge
    } else if p.text.is_empty() {
        let _ = p.dropped_sensitive;
        MarkText::Empty
    } else {
        MarkText::Text(p.text)
    }
}

/// Project the inclusive scalar range of a text object's cached window to secret-free text.
///
/// The X-11 classifier is stateful (prompt-following and PEM lines), so a window whose first
/// line is not at offset 0 is only copied when the model carries a trusted prefix state from a
/// window that started at 0; otherwise the copy fails closed. A terminal screen model holds only
/// the visible rows, so a header that scrolled off its top cannot be replayed here.
pub(crate) fn project_text(model: &TextModel, a: u32, b: u32) -> MarkText {
    let (start, end) = if a <= b {
        (a, b.saturating_add(1))
    } else {
        (b, a.saturating_add(1))
    };
    let Some(mut filter) = model.secret_prefix_state() else {
        return MarkText::Empty;
    };
    let mut out = String::new();
    for line in &model.lines {
        let secret = filter.is_secret(&line.text);
        let line_end = line.range.end;
        let lo = start.max(line.range.start);
        let hi = end.min(line_end);
        if lo < hi {
            if secret {
                continue;
            }
            let display_len = u32::try_from(line.text.chars().count()).unwrap_or(u32::MAX);
            let rel_lo = lo.saturating_sub(line.range.start).min(display_len);
            let rel_hi = hi.saturating_sub(line.range.start).min(display_len);
            if rel_lo < rel_hi {
                // Distinct lines are block boundaries: one newline between their pieces even
                // though the next line's scalar range starts where the previous line's ends.
                if !out.is_empty() && MarkText::push_out(&mut out, "\n").is_err() {
                    return MarkText::TooLarge;
                }
                let piece: String = line
                    .text
                    .chars()
                    .skip(rel_lo as usize)
                    .take((rel_hi - rel_lo) as usize)
                    .collect();
                if MarkText::push_out(&mut out, &piece).is_err() {
                    return MarkText::TooLarge;
                }
            }
        }
        if line.range.start > end {
            break;
        }
    }
    if out.is_empty() {
        MarkText::Empty
    } else {
        MarkText::Text(out)
    }
}

/// Find the position of a Screen mark in `model` (same model: exact zone and offset; rebuilt
/// model: the anchored node's first zone, RA-1).
pub(crate) fn screen_mark_pos(model: &LineModel, mark: &CopyMark) -> Option<FlatPos> {
    let zs = model.by_node.get(&mark.target)?;
    let mut fallback = None;
    for g in zs.iter().copied() {
        let (line, zone) = model.locate(g)?;
        let len = model
            .line_zones(line as usize)
            .get(usize::from(zone))
            .map_or(0, |z| {
                u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX)
            });
        let p = pos_at(model, line, zone, mark.offset.min(len.saturating_sub(1)))?;
        if model
            .lines
            .get(line as usize)
            .is_some_and(|l| hash_line(&l.text) == mark.line_hash)
        {
            return Some(p);
        }
        if fallback.is_none() {
            fallback = Some(p);
        }
    }
    fallback
}

/// The scalar column (0-based) of `pos` in its line's joined text (CL-4: zones joined by one
/// space).
pub(crate) fn line_column(model: &LineModel, pos: &FlatPos) -> u32 {
    let Some(l) = model.lines.get(pos.line as usize) else {
        return pos.offset;
    };
    let zones = model.line_zones(pos.line as usize);
    let mut col = 0u32;
    for (i, z) in zones.iter().enumerate() {
        if i == usize::from(pos.zone) {
            return col.saturating_add(pos.offset);
        }
        let len = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
        col = col.saturating_add(len).saturating_add(1);
    }
    let _ = l;
    col
}

/// The inclusive document range between the mark and the character under `cur`, as `[lo, hi)`.
pub(crate) fn doc_range(model: &DocModel, mark: &CopyMark, cur: &FlatPos) -> Option<(u32, u32)> {
    let a = mark.offset;
    let c = model.flat_origin(cur);
    let total = model.with_doc(gorca_doc::web::WebDoc::text_len);
    if total == 0 {
        return None;
    }
    let lo = a.min(c).min(total);
    let hi = a.max(c).saturating_add(1).min(total);
    (lo < hi).then_some((lo, hi))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey, TextUnitAt};

    use super::*;

    fn text_model() -> TextModel {
        let app = AppId {
            connector: ConnectorId(0),
            serial: 1,
        };
        let node = NodeKey {
            app,
            local: LocalId(1),
        };
        TextModel::new(node, app, node, ModelId(1))
    }

    fn unit(range: std::ops::Range<u32>, text: &str) -> TextUnitAt {
        TextUnitAt {
            range,
            text: Arc::from(text),
        }
    }

    #[test]
    fn r6_m1_text_copy_drops_prompt_following_lines_and_fails_closed_after_window_slide() {
        // Same window: the prompt precedes the secret line and X-11 marks the next lines secret.
        let mut m = text_model();
        assert!(m.apply_reply(&unit(0..10, "Password:\n"), 0, Some(0)));
        assert!(m.apply_reply(&unit(10..18, "hunter2\n"), 10, Some(1)));
        assert_eq!(project_text(&m, 10, 16), MarkText::Empty);

        // A fresh window fetched at offset 10 never saw the prompt: fail closed.
        let mut start_late = text_model();
        assert!(start_late.apply_reply(&unit(10..18, "hunter2\n"), 10, Some(1)));
        assert_eq!(project_text(&start_late, 10, 16), MarkText::Empty);

        // A window that started at 0 and then slid forward carries the prefix state.
        let mut slipped = text_model();
        let mut start = 0u32;
        for i in 0..65u32 {
            let (text, len) = match i {
                0 => ("Password:\n".to_owned(), 10),
                1 => ("hunter2\n".to_owned(), 8),
                _ => (format!("line{i:03}\n"), 8),
            };
            let end = start + len;
            assert!(slipped.apply_reply(&unit(start..end, &text), start, Some(i)));
            start = end;
        }
        assert!(slipped.base_offset >= 10, "the window slid past the prompt");
        assert_eq!(project_text(&slipped, 10, 16), MarkText::Empty);
        assert_eq!(
            project_text(&slipped, 34, 40),
            MarkText::Text("line004".to_owned()),
            "the prompt context carried over the slide but the later line stays copyable"
        );
    }
}
