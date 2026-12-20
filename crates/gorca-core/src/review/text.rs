// SPDX-License-Identifier: GPL-3.0-or-later
//! Text source for object review over a whole text node (ADR-0035 2.4, S-13).
//!
//! [`TextModel`] is a bounded 64-line window filled with `TextQuery::AtOffset` replies.  Every
//! move inside the window is pure arithmetic over the cached lines (zero IPC); a move past an
//! edge asks for the adjacent line interactively and prefetches the other side in the background.
//! A node the connector refuses or does not answer falls back to its flat presentation text and
//! is remembered as not text-capable for this navigator (see `review/commands.rs`).

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gorca_i18n::{MsgId as M, t};
use gorca_model::{AppId, Epoch, NodeKey, TextLine, TextUnit, TextUnitAt, UttId};
use gorca_rt::BudgetClass;
use smallvec::SmallVec;

use super::cursor::ModelId;
use super::flat::FlatMove;
use super::model::{
    LineRef, LineSource, LineView, ReviewLines, SearchRef, ZoneKind, ZoneRef, ZoneTarget,
};
use super::segment::{Dir, TextUnits, Unit, slice};
use crate::find::SecretLines;
use crate::text::say_all::LOOK_AHEAD;
use crate::text::{TextOp, TextReqId};

/// Lines held around the navigator's position (ADR-0035 2.4, the TX-2 bound).
pub const WINDOW_LINES: usize = 64;
/// Lines prefetched on each side of the anchor.
const HALF_WINDOW: usize = WINDOW_LINES / 2;
/// Requests one prefetch run may send before it gives up (bounded task work).
const PREFETCH_CAP: u8 = 72;
/// Longest line accepted into the window, in bytes. One very long line must not grow the model
/// beyond the review text budget.
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Synthetic row height for a text line with no surface geometry (GX-1).
const ROW_H: i32 = 16;
/// Highest offset the review text model emits toward the wire: `i32::MAX - 2`, strictly below
/// the `i32::MAX - 1` margin (GTK3/GTK4 assert on `GetStringAtOffset(i32::MAX, LINE)` and their
/// offset arithmetic needs room; R9-M2, R10-S2).
pub(crate) const MAX_LINE_OFFSET: u32 = (i32::MAX - 2) as u32;

/// One step over the text model: a finished move or the line that must be fetched first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TextStep {
    Ready(TextOut),
    /// The interactive fetch needed before the move can be retried.
    Need {
        offset: u32,
        hint: Option<u32>,
    },
}

/// The result of a move inside the cached window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TextOut {
    /// Scalar offset in the node.
    pub offset: u32,
    /// Absolute line index when known.
    pub line: Option<u32>,
    pub said: String,
    pub boundary: bool,
}

/// Direction of one background prefetch request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum PrefetchDir {
    Back,
    Fwd,
}

/// A prefetch request the Reader must send as a `TextFetch` effect.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct TextFetchSpec {
    pub offset: u32,
    pub hint: Option<u32>,
    pub dir: PrefetchDir,
}

/// `review.say_all` over a Text model: walks lines forward, keeping up to [`LOOK_AHEAD`] lines
/// queued at the speech lane and fetching the next line when the window reaches its edge.
#[derive(Debug)]
pub(crate) struct TextSayAll {
    pub node: NodeKey,
    pub epoch: Epoch,
    /// Offset of the next line to read (the current cursor offset for the first line).
    pub next_offset: u32,
    /// Absolute index of the next line when known (a hint for the fetch and immediate lookup).
    pub next_line: Option<u32>,
    /// Chunks handed to the speech lane and not yet reported ended or stopped.
    pub active: SmallVec<[UttId; 4]>,
    /// A say-all line fetch in flight.
    pub pending_fetch: Option<TextReqId>,
    pub started: bool,
    pub exhausted: bool,
}

impl TextSayAll {
    pub(crate) fn new(node: NodeKey, epoch: Epoch, offset: u32, line: Option<u32>) -> Self {
        Self {
            node,
            epoch,
            next_offset: offset,
            next_line: line,
            active: SmallVec::new(),
            pending_fetch: None,
            started: false,
            exhausted: false,
        }
    }

    pub(crate) fn has_room(&self) -> bool {
        self.pending_fetch.is_none() && self.active.len() < LOOK_AHEAD && !self.exhausted
    }
}

#[derive(Clone, Debug, Default)]
enum PrefetchState {
    #[default]
    Idle,
    Need {
        dir: PrefetchDir,
        offset: u32,
        hint: Option<u32>,
    },
    Wait {
        req: TextReqId,
        dir: PrefetchDir,
        offset: u32,
        hint: Option<u32>,
    },
}

/// A lazy text-object line model (ADR-0035 2.4): a bounded 64-line `AtOffset` window around the
/// navigator's position.
#[derive(Clone)]
pub struct TextModel {
    pub node: NodeKey,
    pub app: AppId,
    pub surface: NodeKey,
    /// The app's text offset unit: line ranges and spans are in this unit (R9-S2).
    pub unit: TextUnit,
    pub generation: u64,
    pub base_line: u32,
    pub base_offset: u32,
    pub lines: Vec<TextLine>,
    pub total: Option<u32>,
    pub cache: ModelId,
    /// The absolute index of `base_line` is known (not an unindexed window reached from Bottom).
    known_index: bool,
    start_reached: bool,
    end_reached: bool,
    /// The offset to probe when Bottom reached the end but got the empty range at the end of a
    /// newline-terminated text.
    probe_back: Option<u32>,
    prefetch: PrefetchState,
    prefetch_anchor: u32,
    prefetch_left: u8,
    /// X-11 classifier state after all lines before the cached window (ADR-0034 S-2). `None`
    /// means the window does not start at offset 0 and the prefix was lost: copy fails closed.
    secret_prefix: Option<SecretLines>,
}

impl std::fmt::Debug for TextModel {
    // Lengths only: the text of a password field must never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextModel")
            .field("node", &self.node)
            .field("surface", &self.surface)
            .field("generation", &self.generation)
            .field("base_line", &self.base_line)
            .field("base_offset", &self.base_offset)
            .field("lines", &self.lines.len())
            .field("total", &self.total)
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

impl TextModel {
    pub fn new(node: NodeKey, app: AppId, surface: NodeKey, cache: ModelId) -> Self {
        Self {
            node,
            app,
            surface,
            unit: TextUnit::Scalar,
            generation: 0,
            base_line: 0,
            base_offset: 0,
            lines: Vec::new(),
            total: None,
            cache,
            known_index: true,
            start_reached: false,
            end_reached: false,
            probe_back: None,
            prefetch: PrefetchState::Idle,
            prefetch_anchor: 0,
            prefetch_left: 0,
            secret_prefix: None,
        }
    }

    /// The X-11 state before the first cached line, when known (the window once started at
    /// offset 0 and no unknown prefix was inserted before it).
    pub(crate) fn secret_prefix_state(&self) -> Option<SecretLines> {
        self.secret_prefix.clone()
    }

    fn pop_front(&mut self) {
        let Some(text) = self.lines.first().map(|l| l.text.clone()) else {
            return;
        };
        if let Some(filter) = self.secret_prefix.as_mut() {
            let _ = filter.is_secret(&text);
        }
        self.lines.remove(0);
    }

    /// Bytes of the cached line text (allocation bound checks).
    pub fn bytes(&self) -> usize {
        self.lines.iter().map(|l| l.text.len()).sum()
    }

    /// The cached line for absolute index `i`, when the index is known or the window is
    /// unindexed and `i` names a local row.
    pub fn line_at(&self, i: u32) -> Option<&TextLine> {
        let idx = self.local_index(i)?;
        self.lines.get(idx)
    }

    fn local_index(&self, i: u32) -> Option<usize> {
        if self.known_index {
            usize::try_from(i.checked_sub(self.base_line)?).ok()
        } else {
            usize::try_from(i).ok()
        }
    }

    fn absolute_index(&self, local: usize) -> Option<u32> {
        if self.known_index {
            self.base_line.checked_add(u32::try_from(local).ok()?)
        } else {
            None
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether the end of the text was reached (the window's last line is the text's last).
    pub(crate) fn at_end(&self) -> bool {
        self.end_reached
    }

    /// Whether a prefetch reply with `req` belongs to this model.
    pub(crate) fn prefetch_waiting(&self, req: TextReqId) -> bool {
        matches!(&self.prefetch, PrefetchState::Wait { req: r, .. } if *r == req)
    }

    /// Drop any running prefetch (a new interactive request or a text change owns the lane).
    pub(crate) fn prefetch_cancel(&mut self) {
        self.prefetch = PrefetchState::Idle;
        self.prefetch_left = 0;
    }

    /// Start prefetching around `anchor_offset`; returns the first request to send, if any.
    pub(crate) fn start_prefetch(&mut self, anchor_offset: u32) -> Option<TextFetchSpec> {
        self.prefetch_cancel();
        self.prefetch_anchor = anchor_offset;
        self.prefetch_left = PREFETCH_CAP;
        self.plan_prefetch()
    }

    /// Record that the request returned by [`TextModel::start_prefetch`] or a previous reply was
    /// sent with `req`.
    pub(crate) fn prefetch_sent(&mut self, req: TextReqId) {
        let state = std::mem::take(&mut self.prefetch);
        if let PrefetchState::Need { dir, offset, hint } = state {
            self.prefetch = PrefetchState::Wait {
                req,
                dir,
                offset,
                hint,
            };
            self.prefetch_left = self.prefetch_left.saturating_sub(1);
        } else {
            self.prefetch = state;
        }
    }

    /// Apply a prefetch `Unit` reply; returns the next prefetch request, if any.
    pub(crate) fn prefetch_reply(
        &mut self,
        req: TextReqId,
        unit: &TextUnitAt,
    ) -> Option<TextFetchSpec> {
        let state = std::mem::take(&mut self.prefetch);
        let PrefetchState::Wait {
            req: wait,
            dir,
            offset,
            hint,
        } = state
        else {
            self.prefetch = state;
            return None;
        };
        if wait != req {
            self.prefetch = state;
            return None;
        }
        let line = normalize_unit(unit);
        let _ = self.prefetch_apply(dir, offset, hint, line);
        self.plan_prefetch()
    }

    fn plan_prefetch(&mut self) -> Option<TextFetchSpec> {
        if self.prefetch_left == 0 || self.lines.is_empty() {
            self.prefetch = PrefetchState::Idle;
            return None;
        }
        let anchor = self.locate(self.prefetch_anchor).unwrap_or(0);
        let before = anchor;
        let after = self.lines.len().saturating_sub(anchor + 1);
        let room = self.lines.len() < WINDOW_LINES;
        let back = room && !self.start_reached && before < HALF_WINDOW;
        let fwd = room && !self.end_reached && after < HALF_WINDOW;
        let dir = if back {
            PrefetchDir::Back
        } else if fwd {
            PrefetchDir::Fwd
        } else {
            self.prefetch = PrefetchState::Idle;
            return None;
        };
        let first = self.lines.first()?;
        let last = self.lines.last()?;
        let (offset, hint) = match dir {
            PrefetchDir::Back => {
                let Some(offset) = first.range.start.checked_sub(1) else {
                    self.start_reached = true;
                    return self.plan_prefetch();
                };
                let hint = if self.known_index {
                    self.base_line.checked_sub(1)
                } else {
                    None
                };
                (offset, hint)
            }
            PrefetchDir::Fwd => {
                let offset = self.next_line_offset(last);
                if offset <= last.range.start {
                    self.end_reached = true;
                    return self.plan_prefetch();
                }
                let hint = if self.known_index {
                    self.base_line
                        .checked_add(u32::try_from(self.lines.len()).unwrap_or(u32::MAX))
                } else {
                    None
                };
                (offset, hint)
            }
        };
        self.prefetch = PrefetchState::Need { dir, offset, hint };
        Some(TextFetchSpec { offset, hint, dir })
    }

    fn prefetch_apply(
        &mut self,
        dir: PrefetchDir,
        offset: u32,
        hint: Option<u32>,
        line: TextLine,
    ) -> bool {
        if is_empty_line(&line) {
            if dir == PrefetchDir::Back
                && line.range.start == offset
                && self.lines.len() < WINDOW_LINES
                && self
                    .lines
                    .first()
                    .is_some_and(|first| self.next_line_offset(&line) == first.range.start)
            {
                // A zero-width blank row before the window (GTK4), including a leading blank at
                // offset 0, contiguous with the first cached line: keep it so backward movement
                // crosses blanks (R9-S2, R10-S3).
                if self.known_index && self.base_line > 0 {
                    self.base_line -= 1;
                }
                self.lines.insert(0, line);
                self.secret_prefix = None;
                self.after_change();
                return false;
            }
            if dir == PrefetchDir::Fwd
                && line.range.start == offset
                && self.lines.len() < WINDOW_LINES
                && self
                    .total
                    .is_some_and(|total| hint.is_some_and(|i| i < total))
                && self
                    .lines
                    .last()
                    .is_some_and(|last| self.next_line_offset(last) == offset)
            {
                // An interior zero-width blank row after the window, proven interior by a known
                // total from an end read (R10-S3).
                self.lines.push(line);
                self.after_change();
                return true;
            }
            match dir {
                PrefetchDir::Back => self.start_reached = true,
                PrefetchDir::Fwd => self.end_reached = true,
            }
            self.after_change();
            return false;
        }
        match dir {
            PrefetchDir::Back => {
                let Some(first) = self.lines.first() else {
                    self.reset_window(line, hint, offset);
                    return false;
                };
                if line.range.start < first.range.start
                    && self.next_line_offset(&line) == first.range.start
                    && self.lines.len() < WINDOW_LINES
                {
                    let start0 = line.range.start == 0;
                    if self.known_index && self.base_line > 0 {
                        self.base_line -= 1;
                    }
                    self.lines.insert(0, line);
                    self.secret_prefix = if start0 {
                        Some(SecretLines::default())
                    } else {
                        None
                    };
                    if start0 {
                        self.start_reached = true;
                        self.known_index = true;
                        self.base_line = 0;
                    }
                    self.after_change();
                    true
                } else if line.range.end < first.range.start {
                    // A gap: the fetched line is not adjacent to the window, so the index
                    // cannot be derived by counting; keep only what is contiguous.
                    self.reset_window(line, None, offset);
                    false
                } else {
                    // The previous line repeated or overlapped: the start of the text was
                    // reached, or the connector cannot give more.
                    self.start_reached = true;
                    if self.lines.first().is_some_and(|f| f.range.start == 0) {
                        self.base_line = 0;
                        self.known_index = true;
                    }
                    false
                }
            }
            PrefetchDir::Fwd => {
                let Some(last) = self.lines.last() else {
                    self.reset_window(line, hint, offset);
                    return false;
                };
                if line.range.end > line.range.start
                    && line.range.start == self.next_line_offset(last)
                    && !(line.range.start == last.range.start && line.range.end == last.range.end)
                {
                    if self.lines.len() >= WINDOW_LINES {
                        return false;
                    }
                    self.lines.push(line);
                    self.after_change();
                    true
                } else if line.range.start > self.next_line_offset(last) {
                    self.reset_window(line, None, offset);
                    false
                } else {
                    self.end_reached = true;
                    false
                }
            }
        }
    }

    /// Apply an interactive `Unit` reply fetched at `at_offset`. `hint` is the absolute line
    /// index expected at `at_offset` when known. False when the reply carried no line (the end).
    pub(crate) fn apply_reply(
        &mut self,
        unit: &TextUnitAt,
        at_offset: u32,
        hint: Option<u32>,
    ) -> bool {
        let line = normalize_unit(unit);
        let empty = is_empty_line(&line);
        let probed = self.probe_back.is_some_and(|p| p == at_offset);
        if probed {
            self.probe_back = None;
        }
        if empty && probed {
            // The back-probe after an empty range at the end also came back empty: there is no
            // last line to land on.
            self.end_reached = true;
            return false;
        }
        // An empty range at a known interior line index is a zero-width blank line (GTK4),
        // not the end of the text; when the total is unknown and the offset is past zero it
        // still reads as the end (R9-S2). The total comes from an end read and survives a
        // window reset, so this is reachable on the forward path without injected state
        // (R10-S3); the reply must be the blank line at the queried offset.
        let known_blank = line.range.start == at_offset
            && self
                .total
                .is_some_and(|total| hint.is_some_and(|i| i < total));
        if empty && at_offset > 0 && at_offset != u32::MAX && !known_blank {
            // `GetStringAtOffset` at the length of a newline-terminated text returns an empty
            // range: there is no line there, the end was reached.
            self.end_reached = true;
            return false;
        }
        if empty && at_offset == u32::MAX {
            if line.range.start == 0 {
                // The whole text is empty: one empty line.
                self.reset_window(line, Some(0), at_offset);
                return true;
            }
            // A newline-terminated text: querying one scalar back returns its last line. The
            // end is not reached until that probe is answered (R5-3).
            self.probe_back = Some(line.range.start.saturating_sub(1));
            return false;
        }
        // A line answered to the back-probe is the last line, whatever its range end says.
        let at_offset = if probed { u32::MAX } else { at_offset };
        if let Some(local) = self.find_same(&line) {
            if let Some(i) = hint
                && self.known_index
                && self.absolute_index(local) != Some(i)
            {
                self.reset_window(line, Some(i), at_offset);
                return true;
            }
            let repeat_at_end =
                at_offset >= line.range.end && at_offset > line.range.start && !empty;
            self.lines[local] = line;
            if repeat_at_end {
                self.end_reached = true;
            }
            if let Some(f) = self.lines.first()
                && f.range.start == 0
            {
                self.start_reached = true;
                if self.known_index {
                    self.base_line = 0;
                }
            }
            self.after_change();
            return true;
        }
        if let Some(i) = hint {
            if self.lines.is_empty() {
                self.reset_window(line, Some(i), at_offset);
                return true;
            }
            if self.known_index {
                let base = self.base_line;
                let len = u32::try_from(self.lines.len()).unwrap_or(u32::MAX);
                if Some(i) == base.checked_add(len) {
                    if self.lines.len() >= WINDOW_LINES {
                        self.pop_front();
                        self.base_line = base.saturating_add(1);
                        self.start_reached = false;
                    }
                    self.lines.push(line);
                    if at_offset == u32::MAX {
                        self.end_reached = true;
                    }
                    self.after_change();
                    return true;
                }
                if i.checked_add(1) == Some(base) {
                    if self.lines.len() >= WINDOW_LINES {
                        self.lines.pop();
                    }
                    let start0 = line.range.start == 0;
                    self.lines.insert(0, line);
                    self.secret_prefix = if start0 {
                        Some(SecretLines::default())
                    } else {
                        None
                    };
                    self.base_line = i;
                    if at_offset == u32::MAX {
                        self.end_reached = true;
                    }
                    self.after_change();
                    return true;
                }
            }
            self.reset_window(line, Some(i), at_offset);
            return true;
        }
        // No index hint: a Bottom read (unindexed) or a fetch around an unknown position.
        if self.lines.is_empty() {
            let index = (line.range.start == 0).then_some(0);
            self.reset_window(line, index, at_offset);
            return true;
        }
        let Some(first) = self.lines.first() else {
            self.reset_window(line, None, at_offset);
            return true;
        };
        let Some(last) = self.lines.last() else {
            self.reset_window(line, None, at_offset);
            return true;
        };
        if line.range.start < first.range.start
            && self.next_line_offset(&line) == first.range.start
            && self.lines.len() < WINDOW_LINES
        {
            let start0 = line.range.start == 0;
            if self.known_index && self.base_line > 0 {
                self.base_line -= 1;
            }
            self.lines.insert(0, line);
            self.secret_prefix = if start0 {
                Some(SecretLines::default())
            } else {
                None
            };
            if self.lines.first().is_some_and(|f| f.range.start == 0) {
                self.start_reached = true;
                self.known_index = true;
                self.base_line = 0;
            }
            if at_offset == u32::MAX {
                self.end_reached = true;
            }
            self.after_change();
            return true;
        }
        if line.range.start == self.next_line_offset(last)
            && line.range.end > line.range.start
            && self.lines.len() < WINDOW_LINES
        {
            self.lines.push(line);
            if at_offset == u32::MAX {
                self.end_reached = true;
            }
            self.after_change();
            return true;
        }
        self.reset_window(line, None, at_offset);
        true
    }

    fn reset_window(&mut self, line: TextLine, hint: Option<u32>, at_offset: u32) {
        let start0 = line.range.start == 0;
        let empty_at_zero = is_empty_line(&line) && at_offset == 0 && start0;
        // An empty range at offset 0 is the whole text only when no known total says there are
        // more lines; a known interior leading blank stays navigable (R10-S3).
        let whole_text_empty = empty_at_zero && self.total.is_none_or(|total| total <= 1);
        let index = if start0 { Some(0) } else { hint };
        self.lines.clear();
        self.secret_prefix = if start0 {
            Some(SecretLines::default())
        } else {
            None
        };
        self.lines.push(line);
        if let Some(i) = index {
            self.base_line = i;
            self.known_index = true;
        } else {
            self.base_line = 0;
            self.known_index = false;
        }
        self.start_reached = start0 || index == Some(0);
        self.end_reached = at_offset == u32::MAX || whole_text_empty;
        self.probe_back = None;
        self.after_change();
    }

    fn after_change(&mut self) {
        if self.lines.is_empty() {
            return;
        }
        if let Some(first) = self.lines.first() {
            self.base_offset = first.range.start;
            if first.range.start == 0 {
                self.secret_prefix = Some(SecretLines::default());
                self.start_reached = true;
                if self.known_index {
                    self.base_line = 0;
                }
            } else if self.known_index && self.base_line > 0 {
                // The window slid forward: the start of the text is no longer cached.
                self.start_reached = false;
            }
        }
        if self.known_index && self.end_reached {
            let len = u32::try_from(self.lines.len()).unwrap_or(u32::MAX);
            self.total = Some(self.base_line.saturating_add(len));
        }
    }

    fn find_same(&self, line: &TextLine) -> Option<usize> {
        self.lines
            .iter()
            .position(|l| l.range == line.range && l.text == line.text)
    }

    /// Drop the cached window without changing the generation (a caret jump out of it).
    pub(crate) fn drop_window(&mut self) {
        self.lines.clear();
        self.secret_prefix = None;
        self.total = None;
        self.base_line = 0;
        self.base_offset = 0;
        self.known_index = false;
        self.start_reached = false;
        self.end_reached = false;
        self.probe_back = None;
        self.prefetch_cancel();
    }

    /// Drop the window after a text change, keeping the anchor line number for the next fetch.
    pub(crate) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.drop_window();
    }

    /// The absolute line index (when known) and raw scalar range of the cached line at `offset`.
    pub(crate) fn line_at_offset(&self, offset: u32) -> Option<(Option<u32>, Range<u32>)> {
        let local = self.locate(offset)?;
        let line = self.lines.get(local)?;
        Some((self.absolute_index(local), line.range.clone()))
    }

    /// Locate the cached line containing scalar offset `offset`.
    fn locate(&self, offset: u32) -> Option<usize> {
        for (i, l) in self.lines.iter().enumerate() {
            if is_empty_line(l) {
                if l.range.start == offset {
                    return Some(i);
                }
            } else if l.range.start <= offset && offset < l.range.end {
                return Some(i);
            } else if offset == l.range.end
                && self
                    .lines
                    .get(i + 1)
                    .is_some_and(|next| next.range.start > offset)
            {
                // The newline gap after a non-last GTK4 line (`0..11`, next `12..25`): the
                // caret at the terminator offset belongs to this line (R9-S2).
                return Some(i);
            }
        }
        // The cursor may sit just past the last line (at the end of a text without a trailing
        // newline). After a newline-terminated line the offset belongs to the next line.
        let last = self.lines.len().checked_sub(1)?;
        let l = self.lines.get(last)?;
        let display = self.display_width(&l.text);
        let no_newline = l.range.end.saturating_sub(l.range.start) <= display;
        (no_newline && offset >= l.range.start && offset <= l.range.end).then_some(last)
    }

    /// The cached line for a cursor position (absolute line hint preferred).
    fn current_line(&self, offset: u32, text_line: Option<u32>) -> Option<usize> {
        if let Some(i) = text_line
            && self.known_index
            && let Some(local) = self.local_index(i)
            && self.lines.get(local).is_some()
        {
            return Some(local);
        }
        self.locate(offset)
    }

    /// The offset immediately before `line` (the previous line's end, including its newline).
    fn previous_offset(line: &TextLine) -> u32 {
        line.range.start.saturating_sub(1)
    }

    fn said_line(line: &TextLine) -> String {
        if line.text.trim().is_empty() {
            String::new()
        } else {
            line.text.to_string()
        }
    }

    fn boundary(offset: u32, line: Option<u32>, said: String) -> TextStep {
        TextStep::Ready(TextOut {
            offset,
            line,
            said,
            boundary: true,
        })
    }

    fn ready(offset: u32, line: Option<u32>, said: String) -> TextStep {
        TextStep::Ready(TextOut {
            offset,
            line,
            said,
            boundary: false,
        })
    }

    fn line_step(&self, local: usize, offset: u32) -> TextStep {
        let Some(l) = self.lines.get(local) else {
            return TextStep::Need { offset, hint: None };
        };
        let line = self.absolute_index(local);
        Self::ready(l.range.start, line, Self::said_line(l))
    }

    /// The edge line a page move clamps to when the page cannot be filled within its fetch
    /// budget: the last cached line going forward, the first going back. It is never reported
    /// as a text boundary, so the next page move continues loading.
    pub(crate) fn page_clamp(&self, forward: bool) -> Option<TextOut> {
        if self.lines.is_empty() {
            return None;
        }
        let target = if forward {
            self.lines.len().saturating_sub(1)
        } else {
            0
        };
        let line = self.lines.get(target)?;
        Some(TextOut {
            offset: line.range.start,
            line: self.absolute_index(target),
            said: Self::said_line(line),
            boundary: false,
        })
    }

    /// One cursor move over the cached window (pure: no IPC, no allocation beyond the result).
    pub(crate) fn step(
        &self,
        offset: u32,
        text_line: Option<u32>,
        mv: FlatMove,
        units: &dyn TextUnits,
    ) -> TextStep {
        let current = self.current_line(offset, text_line);
        if matches!(mv, FlatMove::Top | FlatMove::Bottom) {
            return self.edge_step(offset, text_line, mv);
        }
        let Some(local) = current else {
            return TextStep::Need {
                offset,
                hint: text_line,
            };
        };
        let Some(line) = self.lines.get(local) else {
            return TextStep::Need {
                offset,
                hint: text_line,
            };
        };
        let abs = self.absolute_index(local);
        let display_len = u32::try_from(line.text.chars().count()).unwrap_or(u32::MAX);
        let content_end = line.range.start.saturating_add(display_len);
        match mv {
            FlatMove::CurLine => Self::ready(offset, abs, Self::said_line(line)),
            FlatMove::PrevLine => {
                if local == 0 {
                    if self.start_reached || abs == Some(0) {
                        return Self::boundary(offset, abs, t(M::ReviewTop).to_owned());
                    }
                    let hint = abs.and_then(|a| a.checked_sub(1));
                    return TextStep::Need {
                        offset: Self::previous_offset(line),
                        hint,
                    };
                }
                self.line_step(local - 1, offset)
            }
            FlatMove::NextLine => {
                if local + 1 < self.lines.len() {
                    return self.line_step(local + 1, offset);
                }
                if self.end_reached {
                    return Self::boundary(offset, abs, t(M::ReviewBottom).to_owned());
                }
                let hint = abs.map(|a| a.saturating_add(1));
                TextStep::Need {
                    offset: self.next_line_offset(line),
                    hint,
                }
            }
            FlatMove::Top | FlatMove::Bottom => self.edge_step(offset, text_line, mv),
            FlatMove::Above | FlatMove::Below => {
                let down = mv == FlatMove::Below;
                let target = if down {
                    if local + 1 < self.lines.len() {
                        Some(local + 1)
                    } else if self.end_reached {
                        return Self::boundary(offset, abs, t(M::ReviewBottom).to_owned());
                    } else {
                        let hint = abs.map(|a| a.saturating_add(1));
                        return TextStep::Need {
                            offset: self.next_line_offset(line),
                            hint,
                        };
                    }
                } else if local > 0 {
                    Some(local - 1)
                } else if self.start_reached || abs == Some(0) {
                    return Self::boundary(offset, abs, t(M::ReviewTop).to_owned());
                } else {
                    let hint = abs.and_then(|a| a.checked_sub(1));
                    return TextStep::Need {
                        offset: Self::previous_offset(line),
                        hint,
                    };
                };
                let Some(tline) = target.and_then(|i| self.lines.get(i)) else {
                    return TextStep::Need {
                        offset,
                        hint: text_line,
                    };
                };
                let tlen = u32::try_from(tline.text.chars().count()).unwrap_or(u32::MAX);
                let rel = offset.saturating_sub(line.range.start).min(display_len);
                let trel = rel.min(tlen.saturating_sub(1));
                Self::ready(
                    tline.range.start.saturating_add(trel),
                    target.and_then(|i| self.absolute_index(i)),
                    Self::said_line(tline),
                )
            }
            FlatMove::PrevPage | FlatMove::NextPage => {
                let page = crate::browse::cursor::LINES_PER_PAGE as usize;
                if mv == FlatMove::PrevPage {
                    if local >= page {
                        self.line_step(local - page, offset)
                    } else if self.start_reached || abs == Some(0) {
                        if local == 0 && (self.start_reached || abs == Some(0)) {
                            Self::boundary(offset, abs, t(M::ReviewTop).to_owned())
                        } else {
                            self.line_step(0, offset)
                        }
                    } else {
                        let hint = self.absolute_index(0).and_then(|a| a.checked_sub(1));
                        TextStep::Need {
                            offset: Self::previous_offset(&self.lines[0]),
                            hint,
                        }
                    }
                } else if local + page < self.lines.len() {
                    self.line_step(local + page, offset)
                } else if self.end_reached {
                    let last = self.lines.len().saturating_sub(1);
                    if last == local {
                        Self::boundary(offset, abs, t(M::ReviewBottom).to_owned())
                    } else {
                        self.line_step(last, offset)
                    }
                } else {
                    let last = self.lines.len().saturating_sub(1);
                    let hint = self.absolute_index(last).map(|a| a.saturating_add(1));
                    TextStep::Need {
                        offset: self.next_line_offset(&self.lines[last]),
                        hint,
                    }
                }
            }
            FlatMove::StartOfLine => {
                let first = units.at(&line.text, 0, Unit::Char);
                let said = first
                    .as_ref()
                    .map(|r| slice(&line.text, r))
                    .unwrap_or_default();
                let at = line
                    .range
                    .start
                    .saturating_add(first.as_ref().map_or(0, |r| r.start));
                Self::ready(at, abs, said)
            }
            FlatMove::EndOfLine => {
                if display_len == 0 {
                    return Self::ready(line.range.start, abs, String::new());
                }
                let r = units.at(&line.text, display_len.saturating_sub(1), Unit::Char);
                match r {
                    Some(r) => {
                        let said = slice(&line.text, &r);
                        Self::ready(line.range.start.saturating_add(r.start), abs, said)
                    }
                    None => Self::ready(content_end.saturating_sub(1), abs, String::new()),
                }
            }
            FlatMove::CurWord | FlatMove::CurChar => {
                let unit = if mv == FlatMove::CurWord {
                    Unit::Word
                } else {
                    Unit::Char
                };
                let rel = offset.saturating_sub(line.range.start).min(display_len);
                let said = units
                    .at(&line.text, rel, unit)
                    .map(|r| slice(&line.text, &r))
                    .unwrap_or_default();
                Self::ready(offset, abs, said)
            }
            FlatMove::NextWord | FlatMove::PrevWord | FlatMove::NextChar | FlatMove::PrevChar => {
                let unit = if matches!(mv, FlatMove::NextWord | FlatMove::PrevWord) {
                    Unit::Word
                } else {
                    Unit::Char
                };
                let fwd = matches!(mv, FlatMove::NextWord | FlatMove::NextChar);
                let dir = if fwd { Dir::Fwd } else { Dir::Back };
                let rel = offset.saturating_sub(line.range.start).min(display_len);
                if let Some(r) = units.next(&line.text, rel, unit, dir) {
                    let said = slice(&line.text, &r);
                    return Self::ready(line.range.start.saturating_add(r.start), abs, said);
                }
                if fwd {
                    self.next_line_unit(local, unit, units, offset)
                } else {
                    self.prev_line_unit(local, unit, units, offset)
                }
            }
        }
    }

    fn edge_step(&self, offset: u32, text_line: Option<u32>, mv: FlatMove) -> TextStep {
        match mv {
            FlatMove::Top => {
                if let Some(first) = self.lines.first()
                    && (self.start_reached || self.base_line == 0 && self.known_index)
                {
                    let abs = self.absolute_index(0);
                    return Self::ready(first.range.start, abs, Self::said_line(first));
                }
                let hint = self.known_index.then_some(0);
                TextStep::Need { offset: 0, hint }
            }
            FlatMove::Bottom => {
                if let Some(probe) = self.probe_back {
                    return TextStep::Need {
                        offset: probe,
                        hint: None,
                    };
                }
                if self.end_reached
                    && let Some(last) = self.lines.last()
                {
                    let idx = self.lines.len().saturating_sub(1);
                    let abs = self.absolute_index(idx);
                    return Self::ready(last.range.start, abs, Self::said_line(last));
                }
                if let Some(total) = self.total
                    && total > 0
                    && let Some(last_idx) = total.checked_sub(1)
                    && let Some(local) = self.local_index(last_idx)
                    && let Some(l) = self.lines.get(local)
                {
                    return Self::ready(l.range.start, Some(last_idx), Self::said_line(l));
                }
                if self.end_reached {
                    return Self::boundary(offset, text_line, t(M::ReviewBottom).to_owned());
                }
                let hint = self.total.and_then(|t| t.checked_sub(1));
                TextStep::Need {
                    offset: u32::MAX,
                    hint,
                }
            }
            FlatMove::CurLine
            | FlatMove::PrevLine
            | FlatMove::NextLine
            | FlatMove::PrevWord
            | FlatMove::CurWord
            | FlatMove::NextWord
            | FlatMove::PrevChar
            | FlatMove::CurChar
            | FlatMove::NextChar
            | FlatMove::StartOfLine
            | FlatMove::EndOfLine
            | FlatMove::PrevPage
            | FlatMove::NextPage
            | FlatMove::Above
            | FlatMove::Below => TextStep::Need {
                offset,
                hint: text_line,
            },
        }
    }

    fn next_line_unit(
        &self,
        local: usize,
        unit: Unit,
        units: &dyn TextUnits,
        offset: u32,
    ) -> TextStep {
        let first_abs = self.absolute_index(local);
        let mut scan = local + 1;
        while let Some(l) = self.lines.get(scan) {
            let r = units.units(&l.text, unit).into_iter().next();
            if let Some(r) = r {
                let said = slice(&l.text, &r);
                return Self::ready(
                    l.range.start.saturating_add(r.start),
                    self.absolute_index(scan),
                    said,
                );
            }
            scan += 1;
        }
        if self.end_reached {
            return Self::boundary(offset, first_abs, t(M::ReviewBottom).to_owned());
        }
        let Some(edge) = self
            .lines
            .len()
            .checked_sub(1)
            .and_then(|i| self.lines.get(i))
        else {
            return TextStep::Need {
                offset,
                hint: self.absolute_index(local).map(|a| a.saturating_add(1)),
            };
        };
        let hint = self
            .absolute_index(self.lines.len().saturating_sub(1))
            .map(|a| a.saturating_add(1));
        TextStep::Need {
            offset: self.next_line_offset(edge),
            hint,
        }
    }

    fn prev_line_unit(
        &self,
        local: usize,
        unit: Unit,
        units: &dyn TextUnits,
        offset: u32,
    ) -> TextStep {
        let cur_abs = self.absolute_index(local);
        let mut scan = local;
        while scan > 0 {
            scan -= 1;
            let Some(l) = self.lines.get(scan) else { break };
            let r = units.units(&l.text, unit).into_iter().next_back();
            if let Some(r) = r {
                let said = slice(&l.text, &r);
                return Self::ready(
                    l.range.start.saturating_add(r.start),
                    self.absolute_index(scan),
                    said,
                );
            }
        }
        if self.start_reached {
            return Self::boundary(offset, cur_abs, t(M::ReviewTop).to_owned());
        }
        let Some(edge) = self.lines.first() else {
            return TextStep::Need {
                offset,
                hint: cur_abs.and_then(|a| a.checked_sub(1)),
            };
        };
        let hint = self.absolute_index(0).and_then(|a| a.checked_sub(1));
        TextStep::Need {
            offset: Self::previous_offset(edge),
            hint,
        }
    }

    /// The width of `text` in the app's offset unit, bounded for offset arithmetic.
    ///
    /// Wire offsets are indexes of characters of the string the application returned: scalars
    /// for GTK/Chromium, and for Gecko its phantom-expanded string where every astral scalar is
    /// followed by a phantom U+FEFF (`gorca-text::units`, ADR-0008 section 8). The width is
    /// therefore the character count of that string, not the UTF-16 code-unit count of
    /// re-encoding it (R10-M1). Byte offsets (the attribute-run unit, not a window unit) count
    /// bytes.
    fn display_width(&self, text: &str) -> u32 {
        let n = match self.unit {
            TextUnit::Scalar | TextUnit::Utf16Bom => text.chars().count(),
            TextUnit::Utf8 => text.len(),
        };
        u32::try_from(n).unwrap_or(u32::MAX).min(MAX_LINE_OFFSET)
    }

    /// The offset where the line after `line` begins, clamped to [`MAX_LINE_OFFSET`] (R9-M2).
    ///
    /// AT-SPI `GetStringAtOffset` line granularity is toolkit-dependent: GTK3 returns the range
    /// including the line terminator (for example `0..12` for `"alpha bravo\n"`), GTK4 returns
    /// it up to the last character (`0..11`). Compare the wire span against the display width
    /// in the app's own text unit (characters of Gecko's phantom-expanded string), so a line
    /// without its terminator starts one unit past the range end (R9-S2). A zero-width line (a
    /// GTK4 blank row) steps past its terminator slot instead of repeating its offset.
    pub(crate) fn next_line_offset(&self, line: &TextLine) -> u32 {
        let next = if line.range.end > line.range.start {
            let display = self.display_width(&line.text);
            let span = line.range.end.saturating_sub(line.range.start);
            if span <= display {
                line.range.end.saturating_add(1)
            } else {
                line.range.end
            }
        } else {
            line.range.start.saturating_add(1)
        };
        next.min(MAX_LINE_OFFSET)
    }
}

fn normalize_unit(unit: &TextUnitAt) -> TextLine {
    let raw_chars = unit.text.chars().count();
    let raw_end = u32::try_from(raw_chars).unwrap_or(u32::MAX);
    let start = unit.range.start.min(MAX_LINE_OFFSET.saturating_sub(1));
    let end = unit
        .range
        .end
        .max(start.saturating_add(raw_end))
        .min(MAX_LINE_OFFSET);
    let trimmed = unit.text.trim_end_matches(['\r', '\n']);
    let text: Arc<str> = if trimmed.len() > MAX_LINE_BYTES {
        let mut end_byte = MAX_LINE_BYTES;
        while !trimmed.is_char_boundary(end_byte) {
            end_byte = end_byte.saturating_sub(1);
        }
        Arc::from(&trimmed[..end_byte])
    } else {
        Arc::from(trimmed)
    };
    TextLine {
        range: start..end,
        text,
        rect: None,
    }
}

fn is_empty_line(line: &TextLine) -> bool {
    line.range.start == line.range.end && line.text.is_empty()
}

fn row_of(i: u32) -> (i32, i32) {
    let row = i32::try_from(i).unwrap_or(i32::MAX / ROW_H);
    let top = row.saturating_mul(ROW_H);
    (top, top.saturating_add(ROW_H))
}

impl TextModel {
    /// The cached line containing `offset` (raw scalar range), with its absolute index if known.
    pub(crate) fn line_containing(&self, offset: u32) -> Option<(Option<u32>, TextLine)> {
        let local = self.locate(offset)?;
        Some((self.absolute_index(local), self.lines.get(local)?.clone()))
    }

    /// One-based line and column of `offset` in the cached window, for `review.where`.
    pub(crate) fn where_at(&self, offset: u32) -> Option<(u32, u32)> {
        let local = self.locate(offset)?;
        let line = self.lines.get(local)?;
        let abs = self.absolute_index(local).unwrap_or_else(|| {
            self.base_line
                .saturating_add(u32::try_from(local).unwrap_or(0))
        });
        let col = offset.saturating_sub(line.range.start).saturating_add(1);
        Some((abs.saturating_add(1), col))
    }

    /// The cached line that starts exactly at `offset` (the next line of a say-all walk),
    /// including a zero-width blank row the pump skips and advances past (R10-S3).
    pub(crate) fn line_starting_at(&self, offset: u32) -> Option<(Option<u32>, TextLine)> {
        let local = self.lines.iter().position(|l| l.range.start == offset)?;
        Some((self.absolute_index(local), self.lines.get(local)?.clone()))
    }
}

impl ReviewLines for TextModel {
    fn source(&self) -> LineSource {
        LineSource::Text
    }

    fn line_count(&self) -> usize {
        self.total
            .and_then(|t| usize::try_from(t).ok())
            .unwrap_or(self.lines.len())
    }

    fn line(&self, i: u32) -> Option<LineView> {
        let l = self.line_at(i)?;
        let (top, bottom) = row_of(i);
        Some(LineView {
            text: Arc::clone(&l.text),
            zones: 1,
            top,
            bottom,
        })
    }

    fn zone_at(&self, i: u32, scalar: u32) -> Option<ZoneRef> {
        let l = self.line_at(i)?;
        let len = u32::try_from(l.text.chars().count()).unwrap_or(u32::MAX);
        let width = self.display_width(&l.text);
        Some(ZoneRef {
            target: ZoneTarget::Node(self.node),
            kind: ZoneKind::Text {
                src: l.range.start..l.range.start.saturating_add(width).min(MAX_LINE_OFFSET),
            },
            text: Arc::clone(&l.text),
            zone: 0,
            offset: scalar.min(len.saturating_sub(1)),
        })
    }

    fn line_of(&self, target: &ZoneTarget) -> Option<LineRef> {
        if *target != ZoneTarget::Node(self.node) || self.lines.is_empty() {
            return None;
        }
        Some(LineRef {
            line: self.base_line,
            zone: 0,
        })
    }

    fn search_surface(&self) -> Option<SearchRef> {
        let lines: Vec<Arc<str>> = self.lines.iter().map(|l| Arc::clone(&l.text)).collect();
        Some(SearchRef::Fixed {
            source: LineSource::Text,
            lines: Arc::from(lines),
        })
    }
}

/// The `ReaderEffect::TextFetch` operation for one line query.
pub(crate) fn line_op(node: NodeKey, offset: u32) -> TextOp {
    TextOp::AtOffset {
        node,
        offset,
        unit: gorca_model::TextGranularity::Line,
    }
}

/// Budget class for a first line / edge miss the user waits on.
pub(crate) const INTERACTIVE_CLASS: BudgetClass = BudgetClass::Interactive;
/// Budget class for neighbour prefetches.
pub(crate) const PREFETCH_CLASS: BudgetClass = BudgetClass::Prefetch;
/// Wait before a review step gives up on an interactive text miss.
pub(crate) const INTERACTIVE_WAIT: Duration = Duration::from_millis(120);

/// An identifier for a new model of `node`, counting offsets in `unit` (R9-S2).
pub(crate) fn new_model(node: NodeKey, surface: NodeKey, unit: TextUnit) -> TextModel {
    let mut model = TextModel::new(node, node.app, surface, super::model::next_model_id());
    model.unit = unit;
    model
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::cursor::ModelId;
    use crate::review::segment::SimpleUnits;
    use gorca_model::{ConnectorId, LocalId};

    fn node(n: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(n),
        }
    }

    fn unit(range: Range<u32>, text: &str) -> TextUnitAt {
        TextUnitAt {
            range,
            text: Arc::from(text),
        }
    }

    fn model() -> TextModel {
        TextModel::new(node(3), node(3).app, node(1), ModelId(7))
    }

    #[test]
    fn a_window_applies_line_replies_and_steps_without_ipc() {
        let mut m = model();
        assert!(m.apply_reply(&unit(0..6, "alpha\n"), 0, Some(0)));
        assert!(m.apply_reply(&unit(6..12, "bravo\n"), 6, Some(1)));
        assert_eq!(m.base_line, 0);
        assert_eq!(m.lines.len(), 2);
        assert_eq!(m.line_count(), 2);
        assert_eq!(m.lines[0].text.as_ref(), "alpha");
        assert_eq!(m.lines[1].text.as_ref(), "bravo");
        assert_eq!(m.lines[0].range, 0..6);
        let u = SimpleUnits;
        let step = m.step(0, Some(0), FlatMove::CurLine, &u);
        assert_eq!(
            step,
            TextStep::Ready(TextOut {
                offset: 0,
                line: Some(0),
                said: "alpha".to_owned(),
                boundary: false,
            })
        );
        let step = m.step(0, Some(0), FlatMove::NextLine, &u);
        assert_eq!(
            step,
            TextStep::Ready(TextOut {
                offset: 6,
                line: Some(1),
                said: "bravo".to_owned(),
                boundary: false,
            })
        );
        // The end is not known yet: a move past the last cached line asks for the next line.
        assert_eq!(
            m.step(6, Some(1), FlatMove::NextWord, &u),
            TextStep::Need {
                offset: 12,
                hint: Some(2)
            }
        );
        let step = m.step(6, Some(1), FlatMove::CurWord, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.said == "bravo"));
    }

    #[test]
    fn a_miss_requests_the_line_at_the_position_and_bottom_probes_the_end() {
        let m = model();
        let u = SimpleUnits;
        assert_eq!(
            m.step(0, None, FlatMove::CurLine, &u),
            TextStep::Need {
                offset: 0,
                hint: None
            }
        );
        // Bottom asks for the end; the hint is absent until the total is known.
        assert_eq!(
            m.step(0, None, FlatMove::Bottom, &u),
            TextStep::Need {
                offset: u32::MAX,
                hint: None
            }
        );
    }

    #[test]
    fn a_64_line_window_keeps_only_the_neighbourhood_and_bounds_bytes() {
        let mut m = model();
        let mut off = 0u32;
        let line = |i: u32, off: u32| {
            let text = format!("line {i}\n");
            let len = u32::try_from(text.chars().count()).unwrap_or(0);
            (unit(off..off + len, &text), off + len)
        };
        for i in 0..32 {
            let (u, next) = line(i, off);
            assert!(m.apply_reply(&u, off, Some(i)));
            off = next;
        }
        // Walking forward past the window drops the oldest rows.
        for i in 32..96 {
            let (u, next) = line(i, off);
            assert!(m.apply_reply(&u, off, Some(i)));
            off = next;
            assert!(m.lines.len() <= WINDOW_LINES);
        }
        assert_eq!(m.base_line, 32);
        assert!(m.total.is_none());
        assert!(m.bytes() <= WINDOW_LINES * MAX_LINE_BYTES);
        assert_eq!(m.line_at(32).map(|l| &*l.text), Some("line 32"));
        assert_eq!(m.line_at(95).map(|l| &*l.text), Some("line 95"));
        assert!(m.line_at(31).is_none());
    }

    #[test]
    fn bottom_reaches_the_last_line_and_prefetch_walks_back_to_the_start() {
        let mut m = model();
        // Bottom query returns the last line (a text without a trailing newline).
        assert!(m.apply_reply(&unit(12..17, "omega"), u32::MAX, None));
        assert!(m.end_reached);
        assert_eq!(m.lines.len(), 1);
        let u = SimpleUnits;
        let step = m.step(12, None, FlatMove::Bottom, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.said == "omega" && !o.boundary));
        // Prefetch backwards: bravo (6..12), alpha (0..6).
        let spec = m.start_prefetch(12).expect("back prefetch");
        assert_eq!(spec.dir, PrefetchDir::Back);
        assert_eq!(spec.offset, 11);
        m.prefetch_sent(TextReqId(1));
        let next = m.prefetch_reply(TextReqId(1), &unit(6..12, "bravo\n"));
        assert!(matches!(
            next,
            Some(TextFetchSpec {
                dir: PrefetchDir::Back,
                ..
            })
        ));
        m.prefetch_sent(TextReqId(2));
        let next = m.prefetch_reply(TextReqId(2), &unit(0..6, "alpha\n"));
        assert!(m.start_reached);
        assert!(m.known_index);
        assert_eq!(m.base_line, 0);
        assert_eq!(m.lines.len(), 3);
        assert_eq!(m.total, Some(3));
        assert!(next.is_none());
        let step = m.step(0, Some(0), FlatMove::Bottom, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.said == "omega" && o.line == Some(2)));
    }

    #[test]
    fn the_review_lines_trait_reports_zones_and_the_window_search_surface() {
        let mut m = model();
        m.apply_reply(&unit(0..6, "alpha\n"), 0, Some(0));
        let lines: &dyn ReviewLines = &m;
        assert_eq!(lines.source(), LineSource::Text);
        assert_eq!(lines.line_count(), 1);
        let l = lines.line(0).expect("line 0");
        assert_eq!(l.text.as_ref(), "alpha");
        assert_eq!(l.zones, 1);
        let z = lines.zone_at(0, 2).expect("zone");
        assert_eq!(z.target, ZoneTarget::Node(node(3)));
        assert_eq!(z.offset, 2);
        assert_eq!(z.kind, ZoneKind::Text { src: 0..5 });
        assert_eq!(
            lines.line_of(&ZoneTarget::Node(node(3))),
            Some(LineRef { line: 0, zone: 0 })
        );
        assert!(lines.line_of(&ZoneTarget::Node(node(9))).is_none());
        let search = lines.search_surface().expect("fixed search surface");
        assert_eq!(search.source(), LineSource::Text);
        assert_eq!(search.line_count(), 1);
        let mut out = String::new();
        assert!(search.read_line(0, &mut out));
        assert_eq!(out, "alpha");
    }

    #[test]
    fn a_refusal_cluster_does_not_leak_into_the_search_surface() {
        // A model only holds lines when the node is not secret; the search surface is exactly
        // those cached display lines (never a raw trailing newline).
        let mut m = model();
        m.apply_reply(&unit(0..7, "secret\n"), 0, Some(0));
        let search = m.search_surface().expect("surface");
        let mut out = String::new();
        assert!(search.read_line(0, &mut out));
        assert_eq!(out, "secret");
    }

    #[test]
    fn invalidation_drops_the_window_and_bumps_the_generation() {
        let mut m = model();
        m.apply_reply(&unit(0..6, "alpha\n"), 0, Some(0));
        m.prefetch_cancel();
        let before = m.generation;
        m.invalidate();
        assert!(m.generation > before);
        assert!(m.lines.is_empty());
        assert!(m.is_empty());
        // The next reply around the anchor repopulates the window.
        assert!(m.apply_reply(&unit(0..11, "alpha beta\n"), 0, Some(0)));
        assert_eq!(m.lines.len(), 1);
    }

    #[test]
    fn r2_text_first_line_is_fast_and_the_window_stays_bounded() {
        let line_text = format!("line {}\n", "x".repeat(1018)); // ~1 KiB + newline
        let raw_len = u32::try_from(line_text.len()).expect("fits u32");
        let u = SimpleUnits;
        let mut samples = Vec::with_capacity(300);
        for _ in 0..300 {
            let t = std::time::Instant::now();
            let mut m = model();
            assert!(m.apply_reply(&unit(0..raw_len, &line_text), 0, Some(0)));
            let step = m.step(0, Some(0), FlatMove::CurLine, &u);
            assert!(matches!(step, TextStep::Ready(_)));
            samples.push(t.elapsed());
            assert_eq!(m.lines.len(), 1);
            assert!(m.bytes() <= MAX_LINE_BYTES);
        }
        samples.sort();
        let p50 = samples[samples.len() / 2];
        let p99 = samples[samples.len() * 99 / 100];
        eprintln!("R2 text first line: p50 {p50:?} p99 {p99:?}");
        let (g50, g99) = if cfg!(debug_assertions) {
            (
                std::time::Duration::from_millis(4),
                std::time::Duration::from_millis(15),
            )
        } else {
            (
                std::time::Duration::from_millis(1),
                std::time::Duration::from_millis(5),
            )
        };
        assert!(p50 <= g50, "p50 {p50:?} over {g50:?} (p99 {p99:?})");
        assert!(p99 <= g99, "p99 {p99:?} over {g99:?} (p50 {p50:?})");

        // Walking far beyond the window keeps at most 64 lines and drops the front, never
        // retaining the whole text in memory.
        let mut m = model();
        let step = 65u32;
        let mut offset = 0u32;
        for i in 0..10_000u32 {
            let text = format!("line {i:05} {}\n", "y".repeat(53));
            assert_eq!(u32::try_from(text.len()).expect("fits u32"), step);
            assert!(m.apply_reply(&unit(offset..offset + step, &text), offset, Some(i)));
            assert!(
                m.lines.len() <= WINDOW_LINES,
                "window at {i}: {}",
                m.lines.len()
            );
            assert!(
                m.bytes() <= WINDOW_LINES * MAX_LINE_BYTES,
                "bytes at {i}: {}",
                m.bytes()
            );
            offset += step;
        }
        assert_eq!(m.lines.len(), WINDOW_LINES);
        assert_eq!(
            m.base_line,
            10_000u32 - u32::try_from(WINDOW_LINES).expect("window fits u32")
        );
        assert_eq!(
            m.total, None,
            "a window never pretends to hold the whole text"
        );
        assert!(
            m.bytes() <= 64 * 80,
            "10k lines do not stay in memory: {} bytes",
            m.bytes()
        );
    }

    #[test]
    fn an_offset_after_a_trailing_newline_is_not_the_old_line() {
        let mut m = model();
        assert!(m.apply_reply(&unit(0..6, "alpha\n"), 0, Some(0)));
        // 6 is the start of the next line, not the end of `alpha`.
        assert!(m.line_at_offset(6).is_none());
        assert!(m.line_containing(6).is_none());
        // Without a trailing newline the end of the last line stays that line.
        let mut n = model();
        assert!(n.apply_reply(&unit(0..5, "alpha"), 0, Some(0)));
        assert!(n.line_at_offset(5).is_some());
        assert!(n.line_containing(5).is_some());
    }

    /// GTK4 `GetStringAtOffset(LINE)` returns ranges that stop before the newline:
    /// `"alpha bravo"` is `0..11`, `"charlie delta"` `12..25`, `"echo foxtrot"` `26..38`, and
    /// the end is the empty range `39..39` (probe of a real GTK4 TextView). Next-line offsets
    /// and adjacency must skip the one-scalar gap without breaking GTK3 ranges that include it.
    #[test]
    fn gtk4_ranges_without_terminators_walk_and_prefetch_both_ways() {
        let u = SimpleUnits;
        let mut m = model();
        assert!(m.apply_reply(&unit(0..11, "alpha bravo"), 0, Some(0)));
        assert!(m.apply_reply(&unit(12..25, "charlie delta"), 12, Some(1)));
        let step = m.step(0, Some(0), FlatMove::NextLine, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.said == "charlie delta" && o.offset == 12));
        assert_eq!(
            m.step(12, Some(1), FlatMove::NextLine, &u),
            TextStep::Need {
                offset: 26,
                hint: Some(2)
            }
        );
        assert!(m.apply_reply(&unit(26..38, "echo foxtrot"), 26, Some(2)));
        let step = m.step(12, Some(1), FlatMove::NextLine, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.said == "echo foxtrot" && o.offset == 26));
        assert_eq!(
            m.step(26, Some(2), FlatMove::NextLine, &u),
            TextStep::Need {
                offset: 39,
                hint: Some(3)
            }
        );
        assert!(!m.apply_reply(&unit(39..39, ""), 39, None));
        assert!(m.end_reached);
        let step = m.step(26, Some(2), FlatMove::NextLine, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.boundary));
        let step = m.step(26, Some(2), FlatMove::Bottom, &u);
        assert!(
            matches!(step, TextStep::Ready(o) if o.said == "echo foxtrot" && o.line == Some(2))
        );

        // Previous line from a GTK4 range asks at start-1 (11) and accepts 0..11.
        let mut p = model();
        assert!(p.apply_reply(&unit(12..25, "charlie delta"), 12, None));
        assert_eq!(
            p.step(12, None, FlatMove::PrevLine, &u),
            TextStep::Need {
                offset: 11,
                hint: None
            }
        );
        assert!(p.apply_reply(&unit(0..11, "alpha bravo"), 11, None));
        assert!(p.start_reached);
        let step = p.step(12, None, FlatMove::PrevLine, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.said == "alpha bravo" && o.line == Some(0)));

        // Forward prefetch: 12, 26, then the end probe at 39.
        let mut f = model();
        assert!(f.apply_reply(&unit(0..11, "alpha bravo"), 0, Some(0)));
        let spec = f.start_prefetch(0).expect("forward prefetch");
        assert_eq!((spec.dir, spec.offset), (PrefetchDir::Fwd, 12));
        f.prefetch_sent(TextReqId(1));
        let spec = f
            .prefetch_reply(TextReqId(1), &unit(12..25, "charlie delta"))
            .expect("second forward prefetch");
        assert_eq!(spec.offset, 26);
        f.prefetch_sent(TextReqId(2));
        let spec = f
            .prefetch_reply(TextReqId(2), &unit(26..38, "echo foxtrot"))
            .expect("end probe prefetch");
        assert_eq!(spec.offset, 39);
        f.prefetch_sent(TextReqId(3));
        assert!(f.prefetch_reply(TextReqId(3), &unit(39..39, "")).is_none());
        assert!(f.end_reached);
        assert_eq!(f.total, Some(3));

        // Backward prefetch from the last line: 38 -> charlie (12..25), 11 -> alpha (0..11).
        let mut b = model();
        assert!(b.apply_reply(&unit(26..38, "echo foxtrot"), u32::MAX, None));
        assert!(b.end_reached);
        let spec = b.start_prefetch(26).expect("back prefetch");
        assert_eq!((spec.dir, spec.offset), (PrefetchDir::Back, 25));
        b.prefetch_sent(TextReqId(1));
        let spec = b
            .prefetch_reply(TextReqId(1), &unit(12..25, "charlie delta"))
            .expect("second back prefetch");
        assert_eq!(spec.offset, 11);
        b.prefetch_sent(TextReqId(2));
        assert!(
            b.prefetch_reply(TextReqId(2), &unit(0..11, "alpha bravo"))
                .is_none()
        );
        assert!(b.start_reached);
        assert_eq!(b.total, Some(3));
        let step = b.step(0, Some(0), FlatMove::Bottom, &u);
        assert!(
            matches!(step, TextStep::Ready(o) if o.said == "echo foxtrot" && o.line == Some(2))
        );
    }
    #[test]
    fn r9_m2_next_line_offset_never_emits_i32_max() {
        let u = SimpleUnits;
        let mut m = model();
        assert!(m.apply_reply(&unit(0..i32::MAX as u32, "three"), 0, Some(0)));
        let step = m.step(0, Some(0), FlatMove::NextLine, &u);
        assert_eq!(
            step,
            TextStep::Need {
                offset: MAX_LINE_OFFSET,
                hint: Some(1)
            }
        );
        assert!(MAX_LINE_OFFSET < i32::MAX as u32 - 1);
        // A line ending at the clamped maximum that still looks terminator-free saturates at
        // the same safe maximum, never i32::MAX.
        let mut n = model();
        let start = MAX_LINE_OFFSET - 1;
        assert!(n.apply_reply(&unit(start..MAX_LINE_OFFSET, "a"), start, Some(0)));
        let next = n.next_line_offset(n.line_at(0).expect("line"));
        assert!(next <= MAX_LINE_OFFSET, "{next}");
        assert_ne!(next, i32::MAX as u32);
    }

    #[test]
    fn r10_m1_gecko_phantom_expanded_lines_measure_width_in_characters() {
        let u = SimpleUnits;
        // Gecko returns the phantom-expanded string: "a😀\u{FEFF}b" has 4 characters (4 wire
        // offsets: 0 a, 1 emoji, 2 phantom, 3 b), while re-encoding it gives 5 UTF-16 code
        // units. Width and ranges follow the string's characters (ADR-0008 section 8).
        let line_text = "a\u{1f600}\u{feff}b";
        let mut m = model();
        m.unit = TextUnit::Utf16Bom;
        // GTK4-style range without the terminator: 0..4; the next line starts at 5.
        assert!(m.apply_reply(&unit(0..4, line_text), 0, Some(0)));
        let line = m.line_at(0).expect("line");
        assert_eq!(m.display_width(&line.text), 4);
        assert_eq!(
            m.next_line_offset(line),
            5,
            "the terminator is one offset past the 4-character range, not the UTF-16 re-encoding"
        );
        let zone = m.zone_at(0, 0).expect("zone");
        assert!(
            matches!(&zone.kind, ZoneKind::Text { src } if *src == (0..4)),
            "zone source range is the 4-character line text, not UTF-16 units: {:?}",
            zone.kind
        );
        assert_eq!(
            m.step(0, Some(0), FlatMove::NextLine, &u),
            TextStep::Need {
                offset: 5,
                hint: Some(1)
            }
        );
        assert!(m.apply_reply(&unit(5..9, "c\u{1f600}\u{feff}d"), 5, Some(1)));
        assert_eq!(
            m.step(0, Some(0), FlatMove::NextLine, &u),
            TextStep::Ready(TextOut {
                offset: 5,
                line: Some(1),
                said: "c\u{1f600}\u{feff}d".to_owned(),
                boundary: false,
            })
        );
        // The newline gap offset 4 belongs to the line before it.
        assert_eq!(
            m.line_containing(4).map(|(_, l)| l.range),
            Some(0..4),
            "end-of-line gap is not lost for non-last lines"
        );
        assert_eq!(m.where_at(4).map(|(line, _)| line), Some(1));

        // Terminator-inclusive GTK3-style range: 0..5 includes the newline at offset 4. The next
        // line still starts at 5, not 6.
        let mut t = model();
        t.unit = TextUnit::Utf16Bom;
        assert!(t.apply_reply(&unit(0..5, &format!("{line_text}\n")), 0, Some(0)));
        let line = t.line_at(0).expect("line");
        assert_eq!(t.display_width(&line.text), 4);
        assert_eq!(t.next_line_offset(line), 5);
        let zone = t.zone_at(0, 0).expect("zone");
        assert!(matches!(&zone.kind, ZoneKind::Text { src } if *src == (0..4)));
        assert_eq!(
            t.step(0, Some(0), FlatMove::NextLine, &u),
            TextStep::Need {
                offset: 5,
                hint: Some(1)
            }
        );

        // Backward prefetch across the gap accepts the phantom line as contiguous.
        let mut b = model();
        b.unit = TextUnit::Utf16Bom;
        assert!(b.apply_reply(&unit(5..9, "c\u{1f600}\u{feff}d"), 5, None));
        let spec = b.start_prefetch(5).expect("back prefetch");
        assert_eq!((spec.dir, spec.offset), (PrefetchDir::Back, 4));
        b.prefetch_sent(TextReqId(1));
        let _ = b.prefetch_reply(TextReqId(1), &unit(0..4, line_text));
        assert!(b.lines.iter().any(|l| l.range == (0..4)));
        assert!(b.start_reached);
    }

    #[test]
    fn r10_s3_forward_zero_width_blank_with_known_total_and_leading_blank_prefetch() {
        let u = SimpleUnits;
        // GTK4 "a\n\nb": line 0 is 0..1, line 1 is the zero-width blank 2..2, line 2 is 3..4.
        // Establish the total (3) through a normal end read, then reset to the top: the total
        // survives the window reset, so the forward blank reply is proven interior without any
        // manually injected state.
        let mut m = model();
        assert!(m.apply_reply(&unit(3..4, "b"), u32::MAX, Some(2)));
        assert_eq!(m.total, Some(3));
        assert!(m.apply_reply(&unit(0..1, "a"), 0, Some(0)));
        assert_eq!(m.total, Some(3));
        assert!(!m.end_reached);
        assert!(m.apply_reply(&unit(2..2, ""), 2, Some(1)));
        assert!(!m.end_reached, "interior zero-width blank is not the end");
        assert_eq!(m.lines.len(), 2);
        assert_eq!(m.next_line_offset(m.line_at(1).expect("blank")), 3);
        assert!(m.apply_reply(&unit(3..4, "b"), 3, Some(2)));
        assert_eq!(m.lines.len(), 3);
        assert_eq!(m.line_containing(1).map(|(_, l)| l.range), Some(0..1));
        assert_eq!(m.line_containing(2).map(|(_, l)| l.range), Some(2..2));
        assert_eq!(m.next_line_offset(m.line_at(2).expect("last")), 5);
        let step = m.step(0, Some(0), FlatMove::NextLine, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.offset == 2 && o.said.is_empty()));
        let step = m.step(2, Some(1), FlatMove::NextLine, &u);
        assert!(matches!(step, TextStep::Ready(o) if o.offset == 3 && o.said == "b"));

        // With no known total, a forward empty reply past offset 0 still ends the text.
        let mut e = model();
        assert!(e.apply_reply(&unit(0..1, "a"), 0, Some(0)));
        assert!(!e.apply_reply(&unit(2..2, ""), 2, Some(1)));
        assert!(e.end_reached);
        assert_eq!(e.lines.len(), 1);
        // An empty reply away from the queried offset is not the interior blank either.
        let mut w = model();
        assert!(w.apply_reply(&unit(3..4, "b"), u32::MAX, Some(2)));
        assert!(w.apply_reply(&unit(0..1, "a"), 0, Some(0)));
        assert!(!w.apply_reply(&unit(5..5, ""), 2, Some(1)));
        assert!(w.end_reached);

        // Backward prefetch keeps a zero-width GTK4 blank row contiguous with the window.
        let mut b = model();
        assert!(b.apply_reply(&unit(3..4, "b"), u32::MAX, None));
        let spec = b.start_prefetch(3).expect("back prefetch");
        assert_eq!((spec.dir, spec.offset), (PrefetchDir::Back, 2));
        b.prefetch_sent(TextReqId(1));
        let next = b.prefetch_reply(TextReqId(1), &unit(2..2, ""));
        assert!(matches!(next, Some(s) if s.dir == PrefetchDir::Back && s.offset == 1));
        assert_eq!(b.lines.len(), 2);
        b.prefetch_sent(TextReqId(2));
        assert!(b.prefetch_reply(TextReqId(2), &unit(0..1, "a")).is_none());
        assert_eq!(b.lines.len(), 3);
        assert!(b.start_reached);
        assert_eq!(b.line_containing(1).map(|(_, l)| l.range), Some(0..1));

        // A leading zero-width blank (offset 0) is contiguous with a line starting at 1 and is
        // cached by backward prefetch (R10-S3).
        let mut l = model();
        assert!(l.apply_reply(&unit(1..2, "a"), 1, None));
        let spec = l
            .start_prefetch(1)
            .expect("back prefetch to the leading blank");
        assert_eq!((spec.dir, spec.offset), (PrefetchDir::Back, 0));
        l.prefetch_sent(TextReqId(1));
        let _ = l.prefetch_reply(TextReqId(1), &unit(0..0, ""));
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.lines[0].range, 0..0);
        assert!(l.start_reached);
        assert_eq!(l.line_containing(0).map(|(_, l)| l.range), Some(0..0));
    }
}
