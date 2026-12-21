// SPDX-License-Identifier: GPL-3.0-or-later
//! Review find surface: a [`FindIndex`] over a [`LineModel`] (geometry, terminal or document).
//!
//! The original coordinate is the flat scalar offset of the line model's text: every line's
//! `text` followed by one newline. [`review_flat_at`] converts a line-model position to that
//! coordinate, and [`review_pos_at`] converts a match back to the line, zone and offset.

use std::sync::atomic::{AtomicU64, Ordering};

use gorca_text::fold::FoldedText;

use super::{FindIndex, MAX_INDEX_SCALARS, SecretLines};
use crate::review::LineModel;
use crate::review::cursor::FlatPos;
use crate::review::model::LineSource;

const CANCEL_CHECK_EVERY_LINES: usize = 64;

/// Build the folded index of `model`.
///
/// `secret_held` is the terminal's fail-closed secret state (`TermState::secret_hold`): while it
/// holds, the whole terminal surface is unsearchable. `None` when the generation changed.
pub fn build_review_index(
    model: &LineModel,
    secret_held: bool,
    cancel: &AtomicU64,
    generation: u64,
) -> Option<FindIndex> {
    let force_secret = secret_held && model.source == LineSource::Terminal;
    let mut folded = FoldedText::new();
    let mut line_starts: Vec<u32> = Vec::with_capacity(model.lines.len());
    let mut orig_lines: Vec<u32> = Vec::with_capacity(model.lines.len());
    let mut line_lens: Vec<u32> = Vec::with_capacity(model.lines.len());
    let mut filter = SecretLines::default();
    let mut flat = 0u32;
    let mut truncated = false;
    let last = model.lines.len().saturating_sub(1);

    for (idx, line) in model.lines.iter().enumerate() {
        if idx % CANCEL_CHECK_EVERY_LINES == 0 && cancel.load(Ordering::Relaxed) != generation {
            return None;
        }
        let text = line.text.as_ref();
        let len = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
        // The filter advances on every line, secret or not (prompt context is stateful); a
        // terminal model's carried lookback flags replace the fresh classification.
        let fresh = filter.is_secret(text);
        let classified = model
            .secret_lines
            .as_ref()
            .and_then(|flags| flags.get(idx).copied())
            .unwrap_or(fresh);
        let secret = force_secret || classified;
        line_starts.push(u32::try_from(folded.orig.len()).unwrap_or(u32::MAX));
        orig_lines.push(flat);
        line_lens.push(len);

        let room = MAX_INDEX_SCALARS.saturating_sub(folded.orig.len());
        let mut tmp = FoldedText::new();
        if secret {
            for i in 0..len {
                tmp.text.push('\0');
                tmp.orig.push(flat.saturating_add(i));
            }
        } else {
            tmp.push(text, flat);
        }
        if tmp.orig.len() > room {
            truncated = true;
        }
        let take = tmp.orig.len().min(room);
        if take < tmp.orig.len() {
            let kept: String = tmp.text.chars().take(take).collect();
            folded.text.push_str(&kept);
        } else {
            folded.text.push_str(&tmp.text);
        }
        folded.orig.extend_from_slice(&tmp.orig[..take]);
        flat = flat.saturating_add(len).saturating_add(1);

        if truncated {
            break;
        }
        if idx < last {
            if folded.orig.len() >= MAX_INDEX_SCALARS {
                truncated = true;
                break;
            }
            folded.text.push('\n');
            folded.orig.push(flat.saturating_sub(1));
        }
    }

    Some(FindIndex::from_review_parts(
        folded,
        line_starts,
        orig_lines,
        line_lens,
        truncated,
    ))
}

/// The flat review coordinate of a position inside `model`.
pub fn review_flat_at(model: &LineModel, pos: &FlatPos) -> Option<u32> {
    let line_idx = pos.line as usize;
    let _line = model.lines.get(line_idx)?;
    let base = model.flat_line_start(line_idx)?;
    let zones = model.line_zones(line_idx);
    let mut cur = 0u32;
    for (i, z) in zones.iter().enumerate() {
        let zlen = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
        if i == usize::from(pos.zone) {
            return Some(
                base.saturating_add(cur)
                    .saturating_add(pos.offset.min(zlen.saturating_sub(1))),
            );
        }
        cur = cur.saturating_add(zlen).saturating_add(1);
    }
    None
}

/// The (zone index in the line, offset inside the zone) of a flat offset inside a line's text.
pub fn review_pos_in_line(model: &LineModel, line: u32, in_line: u32) -> Option<(u16, u32)> {
    let zones = model.line_zones(line as usize);
    let mut cur = 0u32;
    for (i, z) in zones.iter().enumerate() {
        let zlen = u32::try_from(z.text.chars().count()).unwrap_or(u32::MAX);
        let end = cur.saturating_add(zlen);
        if in_line < end || i + 1 == zones.len() {
            let off = in_line.saturating_sub(cur).min(zlen.saturating_sub(1));
            return Some((u16::try_from(i).ok()?, off));
        }
        cur = end.saturating_add(1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::ZoneTarget;
    use crate::review::terminal::held_model;
    use gorca_model::{AppId, ConnectorId, LocalId, NodeKey};
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    fn node() -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(1),
        }
    }

    #[test]
    fn a_fixed_line_model_folds_maps_and_wraps() {
        let model = held_model(
            node().app,
            node(),
            "alpha beta\ngamma alpha",
            Instant::now(),
        );
        let cancel = AtomicU64::new(0);
        let idx = build_review_index(&model, false, &cancel, 0).expect("index");
        assert_eq!(idx.review_line_len(0), Some(10));
        assert_eq!(
            idx.review_line_at(11),
            Some((1, 0)),
            "second line starts at 11"
        );
        let out = idx
            .search_folded(
                "alpha",
                0,
                super::super::FindDir::Forward,
                false,
                true,
                &cancel,
                0,
            )
            .expect("search");
        assert_eq!(
            out,
            super::super::FindOutcome::Found {
                orig: 0,
                wrapped: false,
                ordinal: 1,
                total: Some(2),
            }
        );
        // Repeat forward skips the match at the origin and finds the wrapped one? The second
        // match is after the origin, so it is not wrapped; then the next repeat wraps.
        let out = idx
            .search_folded(
                "alpha",
                0,
                super::super::FindDir::Forward,
                true,
                true,
                &cancel,
                0,
            )
            .expect("search");
        assert_eq!(
            out,
            super::super::FindOutcome::Found {
                orig: 17,
                wrapped: false,
                ordinal: 2,
                total: Some(2),
            }
        );
        let out = idx
            .search_folded(
                "alpha",
                17,
                super::super::FindDir::Forward,
                true,
                true,
                &cancel,
                0,
            )
            .expect("search");
        assert_eq!(
            out,
            super::super::FindOutcome::Found {
                orig: 0,
                wrapped: true,
                ordinal: 1,
                total: Some(2),
            }
        );
    }

    #[test]
    fn terminal_secret_lines_and_secret_hold_are_unsearchable() {
        let model = held_model(
            node().app,
            node(),
            "hello canary\nPassword: hunter2\nhunter2 canary",
            Instant::now(),
        );
        let cancel = AtomicU64::new(0);
        let idx = build_review_index(&model, false, &cancel, 0).expect("index");
        let out = idx
            .search_folded(
                "hunter2",
                0,
                super::super::FindDir::Forward,
                false,
                true,
                &cancel,
                0,
            )
            .expect("search");
        // The password prompt line and the three lines after it are dropped (X-11): no match.
        assert_eq!(out, super::super::FindOutcome::NoMatches);
        let out = idx
            .search_folded(
                "canary",
                0,
                super::super::FindDir::Forward,
                false,
                true,
                &cancel,
                0,
            )
            .expect("search");
        assert_eq!(
            out,
            super::super::FindOutcome::Found {
                orig: 6,
                wrapped: false,
                ordinal: 1,
                total: Some(1),
            },
            "only the visible line stays searchable; the prompt and following lines are dropped"
        );
        let idx = build_review_index(&model, true, &cancel, 0).expect("index");
        let out = idx
            .search_folded(
                "hello",
                0,
                super::super::FindDir::Forward,
                false,
                true,
                &cancel,
                0,
            )
            .expect("search");
        assert_eq!(
            out,
            super::super::FindOutcome::NoMatches,
            "secret hold hides all"
        );
    }

    #[test]
    fn review_flat_at_includes_earlier_lines() {
        let model = held_model(node().app, node(), "a 123\nb 456", Instant::now());
        let pos = FlatPos {
            model: model.id,
            line: 1,
            zone: 0,
            offset: 2,
            anchor: crate::review::cursor::ZoneAnchor {
                node: ZoneTarget::Node(node()),
                src_start: 0,
                y_mid: 0,
                line_hash: 0,
            },
        };
        // "a 123" (5 scalars) + '\n' = line 1 at flat 6; offset 2 inside it is flat 8.
        assert_eq!(review_flat_at(&model, &pos), Some(8));
        assert_eq!(review_pos_in_line(&model, 1, 2), Some((0, 2)));
    }

    #[test]
    fn review_pos_at_maps_zone_offsets() {
        let model = held_model(node().app, node(), "a 123", Instant::now());
        let pos = FlatPos {
            model: model.id,
            line: 0,
            zone: 0,
            offset: 2,
            anchor: crate::review::cursor::ZoneAnchor {
                node: ZoneTarget::Node(node()),
                src_start: 0,
                y_mid: 0,
                line_hash: 0,
            },
        };
        let flat = review_flat_at(&model, &pos).expect("flat");
        assert_eq!(flat, 2);
        assert_eq!(review_pos_in_line(&model, 0, flat), Some((0, 2)));
    }
}
