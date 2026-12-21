// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure braille layout: joins, wrapping, viewport, cursor/selection indicators, status cells and
//! positional routing (ADR-0009 section 4).

use smallvec::SmallVec;

use crate::cell::{Cell, DOT7, DOTS_6_MASK};
use crate::config::{CursorStyle, EffectiveDots, MAX_DISPLAY_COLS, MAX_DISPLAY_ROWS, StatusCells};
use crate::keys::{PanDir, PanStep};
use crate::present::{CellRoute, Join, LangTag, PresentKind, Selection};
use crate::translate::TranslatedPresentation;

/// Maximum cells in one frame; cursor cell indices are `u16` (ADR-0009 section 3.1).
pub const MAX_FRAME_CELLS: usize = u16::MAX as usize;
/// Minimum content width for keeping status cells; narrower displays suppress them.
pub const MIN_STATUS_CONTENT_COLS: u16 = 8;

/// BRF mode letters (dots 1..=6 only), tested against the BRF letter table.
/// Focus `f`.
pub const STATUS_MODE_FOCUS: u8 = 0x0B;
/// Browse `b`.
pub const STATUS_MODE_BROWSE: u8 = 0x03;
/// Review `r`.
pub const STATUS_MODE_REVIEW: u8 = 0x17;
/// Chooser `c`.
pub const STATUS_MODE_CHOOSER: u8 = 0x09;
/// Prompt `p`.
pub const STATUS_MODE_PROMPT: u8 = 0x0F;
/// PassThrough `t`.
pub const STATUS_MODE_PASSTHROUGH: u8 = 0x1E;
/// InputHelp `h`.
pub const STATUS_MODE_INPUT_HELP: u8 = 0x13;
/// Whole-secret withheld `x`.
pub const STATUS_WITHHELD: u8 = 0x2D;
/// Flash active `m`.
pub const STATUS_FLASH: u8 = 0x0D;
/// Selection `s`.
pub const STATUS_SELECTION: u8 = 0x0E;
/// Content continues right `>` (dots 3-4-5).
pub const STATUS_MORE_RIGHT: u8 = 0x1C;
/// Content continues left `<` (dots 1-2-6).
pub const STATUS_MORE_LEFT: u8 = 0x23;

/// The Reader's current mode (left status cell).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum BrailleMode {
    /// Normal focus mode.
    #[default]
    Focus,
    /// Browse mode.
    Browse,
    /// Review mode.
    Review,
    /// Chooser modal.
    Chooser,
    /// Prompt modal.
    Prompt,
    /// Pass-through mode.
    PassThrough,
    /// Input help / learn mode.
    InputHelp,
}

impl BrailleMode {
    /// The BRF mode letter mask (dots 1..=6).
    #[must_use]
    pub const fn glyph(self) -> Cell {
        let mask = match self {
            BrailleMode::Focus => STATUS_MODE_FOCUS,
            BrailleMode::Browse => STATUS_MODE_BROWSE,
            BrailleMode::Review => STATUS_MODE_REVIEW,
            BrailleMode::Chooser => STATUS_MODE_CHOOSER,
            BrailleMode::Prompt => STATUS_MODE_PROMPT,
            BrailleMode::PassThrough => STATUS_MODE_PASSTHROUGH,
            BrailleMode::InputHelp => STATUS_MODE_INPUT_HELP,
        };
        Cell(mask & DOTS_6_MASK)
    }
}

/// Dimensions and reported cell size of a Ready display.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DisplayInfo {
    /// Hardware columns.
    pub cols: u16,
    /// Hardware rows.
    pub rows: u16,
    /// Reported `DEVICE_CELL_SIZE` (6 or 8; 0/other defaults to 8).
    pub cell_dots: u8,
}

impl DisplayInfo {
    /// Build display info.
    #[must_use]
    pub const fn new(cols: u16, rows: u16, cell_dots: u8) -> DisplayInfo {
        DisplayInfo {
            cols,
            rows,
            cell_dots,
        }
    }
}

/// Cursor output for the helper to write.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum CursorOut {
    /// No cursor.
    #[default]
    None,
    /// Dots 7/8 OR-ed into the content cell (already applied to `Frame::cells`).
    Overlay {
        /// 0-based display cell (row-major, status cells included).
        cell: u16,
        /// OR mask applied to the cell.
        mask: u8,
    },
    /// BrlAPI server cursor; the helper writes `cursor = cell + 1`.
    Server {
        /// 0-based display cell.
        cell: u16,
    },
}

/// A laid-out display frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    /// Display columns (hardware width, clamped to the defensive bound).
    pub cols: u16,
    /// Display rows (clamped to the defensive bound).
    pub rows: u16,
    /// Row-major `cols * rows` cells, status cells and padding included.
    pub cells: Vec<Cell>,
    /// Cursor output.
    pub cursor: CursorOut,
    /// Row-major `cols * rows` routing targets; status/padding/off-window/withheld -> `None`.
    pub routes: Vec<CellRoute>,
    /// Logical content cells (after joins).
    pub content_len: u32,
    /// First logical content cell shown.
    pub window: u32,
}

impl Frame {
    /// The cell at `(col, row)`, if inside the frame.
    #[must_use]
    pub fn cell(&self, col: u16, row: u16) -> Option<Cell> {
        if col >= self.cols || row >= self.rows {
            return None;
        }
        let idx = usize::from(row) * usize::from(self.cols) + usize::from(col);
        self.cells.get(idx).copied()
    }

    /// The route at a 0-based display cell index.
    #[must_use]
    pub fn route(&self, cell: usize) -> CellRoute {
        self.routes.get(cell).copied().unwrap_or(CellRoute::None)
    }
}

/// Requested window start supplied by the helper.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct Viewport {
    /// First logical content cell to show.
    pub start: u32,
}

/// Layout policy derived from the effective configuration and the Reader mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LayoutPolicy {
    /// Effective dots (6 or 8).
    pub dots: EffectiveDots,
    /// Cursor style.
    pub cursor: CursorStyle,
    /// Status columns setting.
    pub status_cells: StatusCells,
    /// Configured logical columns (`0` = hardware columns).
    pub display_size: u16,
    /// Reader's current mode (used for the left status glyph and for notice/withheld).
    pub mode: BrailleMode,
}

impl Default for LayoutPolicy {
    fn default() -> Self {
        LayoutPolicy {
            dots: EffectiveDots::Eight,
            cursor: CursorStyle::Dots78,
            status_cells: StatusCells::Off,
            display_size: 0,
            mode: BrailleMode::Focus,
        }
    }
}

impl LayoutPolicy {
    /// Build a policy.
    #[must_use]
    pub const fn new(
        dots: EffectiveDots,
        cursor: CursorStyle,
        status_cells: StatusCells,
        display_size: u16,
        mode: BrailleMode,
    ) -> LayoutPolicy {
        LayoutPolicy {
            dots,
            cursor,
            status_cells,
            display_size,
            mode,
        }
    }

    /// Effective logical columns for a display (clamped to hardware columns).
    #[must_use]
    pub fn effective_cols(&self, display: &DisplayInfo) -> u16 {
        let hard = display.cols.min(MAX_DISPLAY_COLS);
        if self.display_size == 0 {
            hard
        } else {
            self.display_size.min(hard)
        }
    }

    /// Status cell layout for `logical_cols` (suppresses status cells when content width < 8).
    #[must_use]
    pub fn status_layout(&self, logical_cols: u16) -> StatusLayout {
        status_layout(self.status_cells, logical_cols)
    }
}

/// Reserved status columns and content width.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct StatusLayout {
    /// Reserved columns total.
    pub reserved: u16,
    /// Left status columns (0 or 1).
    pub left_cols: u16,
    /// Right status columns (0 or 1).
    pub right_cols: u16,
    /// Content columns.
    pub content_cols: u16,
    /// True when status cells were requested but suppressed for a narrow display.
    pub suppressed: bool,
}

/// Compute the status layout for a logical width.
#[must_use]
pub fn status_layout(status: StatusCells, logical_cols: u16) -> StatusLayout {
    if logical_cols == 0 {
        return StatusLayout::default();
    }
    let want = status.cols();
    if want > 0 && logical_cols.saturating_sub(want) < MIN_STATUS_CONTENT_COLS {
        return StatusLayout {
            reserved: 0,
            left_cols: 0,
            right_cols: 0,
            content_cols: logical_cols,
            suppressed: true,
        };
    }
    let left_cols = u16::from(status.has_left());
    let right_cols = u16::from(status.has_right());
    StatusLayout {
        reserved: left_cols + right_cols,
        left_cols,
        right_cols,
        content_cols: logical_cols.saturating_sub(left_cols + right_cols),
        suppressed: false,
    }
}

struct RegionSpan {
    region: usize,
    start: u32,
    len: u32,
}

fn region_spans(translated: &TranslatedPresentation) -> (SmallVec<[RegionSpan; 4]>, u32) {
    let mut spans = SmallVec::new();
    let mut pos = 0_u32;
    for (index, region) in translated.regions.iter().enumerate() {
        if index > 0 && region.join == Join::Space {
            pos = pos.saturating_add(1);
        }
        let len = u32::try_from(region.cells.len()).unwrap_or(u32::MAX);
        spans.push(RegionSpan {
            region: index,
            start: pos,
            len,
        });
        pos = pos.saturating_add(len);
    }
    (spans, pos)
}

/// Logical content length in cells: all region cells plus join blanks.
#[must_use]
pub fn content_length(translated: &TranslatedPresentation) -> u32 {
    region_spans(translated).1
}

fn frame_dims(display: DisplayInfo) -> (u16, u16) {
    let cols = display.cols.min(MAX_DISPLAY_COLS);
    let rows = if cols == 0 {
        display.rows.min(MAX_DISPLAY_ROWS)
    } else {
        let max_rows = u16::try_from(MAX_FRAME_CELLS / usize::from(cols)).unwrap_or(0);
        display.rows.min(MAX_DISPLAY_ROWS).min(max_rows)
    };
    (cols, rows)
}

/// The logical content cell of the presentation cursor, if mapped and not withheld.
#[must_use]
pub fn cursor_content_cell(translated: &TranslatedPresentation) -> Option<u32> {
    if translated.withheld {
        return None;
    }
    let anchor = translated.cursor?;
    let region_idx = usize::from(anchor.region);
    let region = translated.regions.get(region_idx)?;
    let local = region.src_cell(anchor.offset)?;
    let (spans, _) = region_spans(translated);
    let span = spans.iter().find(|s| s.region == region_idx)?;
    if local >= span.len {
        return None;
    }
    span.start.checked_add(local)
}

fn selection_range(
    translated: &TranslatedPresentation,
    spans: &[RegionSpan],
) -> Option<(usize, u32, u32)> {
    if translated.withheld {
        return None;
    }
    let selection: Selection = translated.selection?;
    let region_idx = usize::from(selection.region);
    let region = translated.regions.get(region_idx)?;
    if !region.mapping_valid || region.cells.is_empty() || selection.end <= selection.start {
        return None;
    }
    let span = spans.iter().find(|s| s.region == region_idx)?;
    let src_len = region.src_len;
    if selection.start >= src_len {
        return None;
    }
    let last_scalar = selection
        .end
        .saturating_sub(1)
        .min(src_len.saturating_sub(1));
    let start_cell = region.src_cell(selection.start)?;
    let end_base = region.src_cell(last_scalar)?;
    let end_cell = end_base.checked_add(1).unwrap_or(span.len).min(
        span.len
            .min(u32::try_from(region.cells.len()).unwrap_or(u32::MAX)),
    );
    if start_cell >= end_cell {
        return None;
    }
    Some((region_idx, start_cell, end_cell))
}

fn status_mode(translated: &TranslatedPresentation, policy_mode: BrailleMode) -> BrailleMode {
    if matches!(
        policy_mode,
        BrailleMode::PassThrough | BrailleMode::InputHelp
    ) {
        return policy_mode;
    }
    if translated.withheld || translated.flash || translated.kind == PresentKind::Notice {
        return policy_mode;
    }
    match translated.kind {
        PresentKind::Focus | PresentKind::Change => BrailleMode::Focus,
        PresentKind::Review => BrailleMode::Review,
        PresentKind::Browse => BrailleMode::Browse,
        PresentKind::Chooser => BrailleMode::Chooser,
        PresentKind::Prompt => BrailleMode::Prompt,
        PresentKind::Info | PresentKind::Notice => policy_mode,
    }
}

struct Geometry {
    hard_cols: u16,
    hard_rows: u16,
    status: StatusLayout,
    content_cols: u16,
    page: u32,
    content_len: u32,
    spans: SmallVec<[RegionSpan; 4]>,
}

fn geometry(
    translated: &TranslatedPresentation,
    display: DisplayInfo,
    policy: &LayoutPolicy,
) -> Geometry {
    let (hard_cols, hard_rows) = frame_dims(display);
    let logical_cols = if policy.display_size == 0 {
        hard_cols
    } else {
        policy.display_size.min(hard_cols)
    };
    let status = policy.status_layout(logical_cols);
    let content_cols = status.content_cols;
    let page = u32::from(content_cols).saturating_mul(u32::from(hard_rows));
    let (spans, content_len) = region_spans(translated);
    Geometry {
        hard_cols,
        hard_rows,
        status,
        content_cols,
        page,
        content_len,
        spans,
    }
}

/// The viewport for a newly shown presentation (ADR-0009 section 4.3): start at 0, then centre
/// the cursor if it lies past the first page.
#[must_use]
pub fn initial_viewport(
    translated: &TranslatedPresentation,
    display: &DisplayInfo,
    policy: &LayoutPolicy,
) -> Viewport {
    let geo = geometry(translated, *display, policy);
    let max_start = geo.content_len.saturating_sub(geo.page);
    let mut start = 0_u32;
    if geo.page > 0
        && let Some(cursor) = cursor_content_cell(translated)
        && cursor >= geo.page
    {
        start = cursor.saturating_sub(geo.page / 2).min(max_start);
    }
    Viewport { start }
}

/// Pan the viewport by page, half page or one cell, clamped to `[0, content_len - page]`.
#[must_use]
pub fn pan_viewport(
    viewport: &Viewport,
    translated: &TranslatedPresentation,
    display: &DisplayInfo,
    policy: &LayoutPolicy,
    dir: PanDir,
    step: PanStep,
) -> Viewport {
    let geo = geometry(translated, *display, policy);
    let max_start = geo.content_len.saturating_sub(geo.page);
    let current = viewport.start.min(max_start);
    if geo.page == 0 {
        return Viewport { start: current };
    }
    let amount = match step {
        PanStep::Page => geo.page,
        PanStep::Half => (geo.page / 2).max(1),
        PanStep::Cell => 1,
    };
    let start = match dir {
        PanDir::Left => current.saturating_sub(amount),
        PanDir::Right => current.saturating_add(amount),
    };
    Viewport {
        start: start.min(max_start),
    }
}

fn cell_and_route(
    translated: &TranslatedPresentation,
    spans: &[RegionSpan],
    logical: u32,
) -> (Cell, CellRoute, Option<usize>, Option<u32>) {
    for span in spans {
        if logical >= span.start && logical < span.start.saturating_add(span.len) {
            let local = logical - span.start;
            let region = &translated.regions[span.region];
            let idx = usize::try_from(local).unwrap_or(usize::MAX);
            let cell = region.cells.get(idx).copied().unwrap_or(Cell::BLANK);
            let route = if translated.withheld {
                CellRoute::None
            } else {
                region.route_at_cell(idx)
            };
            return (cell, route, Some(span.region), Some(local));
        }
    }
    (Cell::BLANK, CellRoute::None, None, None)
}

/// Lay out a translated presentation for a display (ADR-0009 section 4).
///
/// The viewport start is clamped and minimal-scroll cursor follow is applied; new-presentation
/// centring is [`initial_viewport`]. `ui_lang` is reserved for status text (status glyphs are
/// dot patterns; no localized words are produced here).
#[must_use]
pub fn layout(
    translated: &TranslatedPresentation,
    viewport: &Viewport,
    display: &DisplayInfo,
    policy: &LayoutPolicy,
    _ui_lang: &LangTag,
) -> Frame {
    let geo = geometry(translated, *display, policy);
    let max_start = geo.content_len.saturating_sub(geo.page);
    let mut window = viewport.start.min(max_start);
    let cursor_cell = if translated.withheld {
        None
    } else {
        cursor_content_cell(translated)
    };
    if let (Some(cursor), true) = (cursor_cell, geo.page > 0) {
        let end = window.saturating_add(geo.page);
        if cursor < window {
            window = cursor;
        } else if cursor >= end {
            window = cursor
                .saturating_add(1)
                .saturating_sub(geo.page)
                .min(max_start);
        }
        window = window.min(max_start);
    }

    let total = usize::from(geo.hard_cols).saturating_mul(usize::from(geo.hard_rows));
    let mut cells = vec![Cell::BLANK; total];
    let mut routes = vec![CellRoute::None; total];

    let selection = selection_range(translated, &geo.spans);
    let content_cols = usize::from(geo.content_cols);
    let six_dot = policy.dots.is_six();

    if content_cols > 0 && geo.hard_rows > 0 {
        let page = usize::try_from(geo.page).unwrap_or(usize::MAX);
        for j in 0..page {
            let logical = window.saturating_add(u32::try_from(j).unwrap_or(u32::MAX));
            if logical >= geo.content_len {
                break;
            }
            let (mut cell, route, region_idx, local) =
                cell_and_route(translated, &geo.spans, logical);
            if six_dot {
                cell = cell.masked6();
            }
            if !six_dot
                && let (Some((sel_region, sel_start, sel_end)), Some(region), Some(local)) =
                    (selection, region_idx, local)
                && region == sel_region
                && local >= sel_start
                && local < sel_end
            {
                cell = cell.with_dots(DOT7);
            }
            let row = j / content_cols;
            let col = j % content_cols;
            let display_col = usize::from(geo.status.left_cols) + col;
            let idx = row * usize::from(geo.hard_cols) + display_col;
            if let Some(slot) = cells.get_mut(idx) {
                *slot = cell;
            }
            if let Some(slot) = routes.get_mut(idx) {
                *slot = route;
            }
        }
    }

    // Status cells (left = mode letter, right = priority flag) on every row.
    if geo.status.reserved > 0 && geo.hard_cols > 0 && geo.hard_rows > 0 {
        let mode = status_mode(translated, policy.mode);
        let left_glyph = mode.glyph();
        let selection_active = selection.is_some();
        let right_glyph = if translated.withheld {
            Cell(STATUS_WITHHELD)
        } else if translated.flash {
            Cell(STATUS_FLASH)
        } else if selection_active {
            Cell(STATUS_SELECTION)
        } else if window.saturating_add(geo.page) < geo.content_len {
            Cell(STATUS_MORE_RIGHT)
        } else if window > 0 {
            Cell(STATUS_MORE_LEFT)
        } else {
            Cell::BLANK
        };
        let right_col = usize::from(geo.status.content_cols) + usize::from(geo.status.left_cols);
        for row in 0..usize::from(geo.hard_rows) {
            let base = row * usize::from(geo.hard_cols);
            if geo.status.left_cols > 0 {
                if let Some(slot) = cells.get_mut(base) {
                    *slot = left_glyph;
                }
                if let Some(slot) = routes.get_mut(base) {
                    *slot = CellRoute::None;
                }
            }
            if geo.status.right_cols > 0 {
                let idx = base + right_col;
                if let Some(slot) = cells.get_mut(idx) {
                    *slot = right_glyph;
                }
                if let Some(slot) = routes.get_mut(idx) {
                    *slot = CellRoute::None;
                }
            }
        }
    }

    let cursor = if let (Some(cursor), true) = (cursor_cell, geo.page > 0) {
        if cursor >= window && cursor < window.saturating_add(geo.page) && content_cols > 0 {
            let j = usize::try_from(cursor - window).unwrap_or(usize::MAX);
            let row = j / content_cols;
            let col = j % content_cols;
            let idx = row * usize::from(geo.hard_cols) + usize::from(geo.status.left_cols) + col;
            if idx < cells.len() {
                let cell_u16 = u16::try_from(idx).unwrap_or(u16::MAX);
                match policy.cursor {
                    CursorStyle::Off => CursorOut::None,
                    CursorStyle::Blink => CursorOut::Server { cell: cell_u16 },
                    CursorStyle::Dots78 | CursorStyle::Dot7 | CursorStyle::Dot8 => {
                        if six_dot {
                            CursorOut::Server { cell: cell_u16 }
                        } else {
                            match policy.cursor.overlay_mask() {
                                Some(mask) => {
                                    cells[idx] = cells[idx].with_dots(mask);
                                    CursorOut::Overlay {
                                        cell: cell_u16,
                                        mask,
                                    }
                                }
                                None => CursorOut::None,
                            }
                        }
                    }
                }
            } else {
                CursorOut::None
            }
        } else {
            CursorOut::None
        }
    } else {
        CursorOut::None
    };

    Frame {
        cols: geo.hard_cols,
        rows: geo.hard_rows,
        cells,
        cursor,
        routes,
        content_len: geo.content_len,
        window,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StatusCells;
    use crate::present::{Anchor, PresentId, RouteMap};
    use crate::translate::{TranslateStats, TranslatedRegion};
    use gorca_model::{AppId, ConnectorId, DocId, Epoch, LocalId, NodeKey};

    fn node(local: u64) -> NodeKey {
        NodeKey {
            app: AppId {
                connector: ConnectorId(1),
                serial: 1,
            },
            local: LocalId(local),
        }
    }

    fn region(cells: &[u8], route: RouteMap, join: Join) -> TranslatedRegion {
        let n = cells.len();
        TranslatedRegion {
            cells: cells.iter().map(|m| Cell(*m)).collect(),
            cell_src: (0..n).map(|i| u32::try_from(i).unwrap()).collect(),
            src_cell: (0..n).map(|i| u32::try_from(i).unwrap()).collect(),
            src_len: u32::try_from(n).unwrap(),
            route,
            join,
            mapping_valid: true,
        }
    }

    fn presentation(regions: Vec<TranslatedRegion>) -> TranslatedPresentation {
        TranslatedPresentation {
            id: PresentId(1),
            epoch: Epoch(1),
            kind: PresentKind::Focus,
            regions: regions.into_iter().collect(),
            cursor: None,
            selection: None,
            withheld: false,
            flash: false,
            ui_lang: LangTag::from_tag("en"),
            stats: TranslateStats::default(),
        }
    }

    fn policy(dots: EffectiveDots, cursor: CursorStyle, status: StatusCells) -> LayoutPolicy {
        LayoutPolicy::new(dots, cursor, status, 0, BrailleMode::Focus)
    }

    #[test]
    fn brf_status_glyphs_match_letters() {
        // Standard BRF letter patterns (dots 1..=6).
        assert_eq!(STATUS_MODE_FOCUS, 0x0B); // f: 1,2,4
        assert_eq!(STATUS_MODE_BROWSE, 0x03); // b: 1,2
        assert_eq!(STATUS_MODE_REVIEW, 0x17); // r: 1,2,3,5
        assert_eq!(STATUS_MODE_CHOOSER, 0x09); // c: 1,4
        assert_eq!(STATUS_MODE_PROMPT, 0x0F); // p: 1,2,3,4
        assert_eq!(STATUS_MODE_PASSTHROUGH, 0x1E); // t: 2,3,4,5
        assert_eq!(STATUS_MODE_INPUT_HELP, 0x13); // h: 1,2,5
        assert_eq!(STATUS_WITHHELD, 0x2D); // x: 1,3,4,6
        assert_eq!(STATUS_FLASH, 0x0D); // m: 1,3,4
        assert_eq!(STATUS_SELECTION, 0x0E); // s: 2,3,4
        assert_eq!(STATUS_MORE_RIGHT, 0x1C); // >: 3,4,5
        assert_eq!(STATUS_MORE_LEFT, 0x23); // <: 1,2,6
        for mode in [
            BrailleMode::Focus,
            BrailleMode::Browse,
            BrailleMode::Review,
            BrailleMode::Chooser,
            BrailleMode::Prompt,
            BrailleMode::PassThrough,
            BrailleMode::InputHelp,
        ] {
            assert_eq!(mode.glyph().mask() & !DOTS_6_MASK, 0);
            assert!(!mode.glyph().is_blank());
        }
    }

    #[test]
    fn joins_and_wrapping_at_width_12() {
        let a = region(&[1, 2, 3], RouteMap::new(), Join::Space);
        let b = region(&[4, 5], RouteMap::new(), Join::Space);
        let c = region(&[6], RouteMap::new(), Join::None);
        let p = presentation(vec![a, b, c]);
        // "123 45" then "6" = 7 content cells.
        assert_eq!(content_length(&p), 7);
        let display = DisplayInfo::new(12, 2, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.cols, 12);
        assert_eq!(frame.rows, 2);
        assert_eq!(frame.content_len, 7);
        assert_eq!(frame.cells.len(), 24);
        assert_eq!(
            frame.cells[..8]
                .iter()
                .map(|c| c.mask())
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 0, 4, 5, 6, 0]
        );
        // Row 2 is blank, content ends at cell 7.
        assert!(frame.cells[12..].iter().all(|c| c.is_blank()));
    }

    #[test]
    fn wrapping_across_two_rows_width_12() {
        let cells: Vec<u8> = (1..=16).collect();
        let p = presentation(vec![region(&cells, RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(12, 2, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.content_len, 16);
        // First 12 on row 0, remaining 4 on row 1.
        assert_eq!(frame.cell(0, 0).unwrap().mask(), 1);
        assert_eq!(frame.cell(11, 0).unwrap().mask(), 12);
        assert_eq!(frame.cell(0, 1).unwrap().mask(), 13);
        assert_eq!(frame.cell(3, 1).unwrap().mask(), 16);
        assert!(frame.cell(4, 1).unwrap().is_blank());
    }

    #[test]
    fn edge_widths_one_zero_forty_eighty() {
        let p = presentation(vec![region(&[1, 2, 3], RouteMap::new(), Join::Space)]);
        for (cols, rows, expected_cells) in [(1, 1, 1), (12, 1, 12), (40, 1, 40), (80, 1, 80)] {
            let display = DisplayInfo::new(cols, rows, 8);
            let frame = layout(
                &p,
                &Viewport::default(),
                &display,
                &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
                &p.ui_lang,
            );
            assert_eq!(frame.cols, cols);
            assert_eq!(frame.cells.len(), expected_cells);
            assert_eq!(frame.routes.len(), expected_cells);
            assert_eq!(frame.content_len, 3);
            assert_eq!(frame.cell(0, 0).unwrap().mask(), 1);
            if cols > 1 {
                assert_eq!(frame.cell(1, 0).unwrap().mask(), 2);
                assert_eq!(frame.cell(2, 0).unwrap().mask(), 3);
            }
        }
        // Zero-cell display: no cells, no cursor, no routes, content still measured.
        let display = DisplayInfo::new(0, 0, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.cols, 0);
        assert_eq!(frame.rows, 0);
        assert!(frame.cells.is_empty());
        assert!(frame.routes.is_empty());
        assert_eq!(frame.cursor, CursorOut::None);
        assert_eq!(frame.content_len, 3);
        assert_eq!(frame.window, 0);
        // Zero columns with rows: still an empty cell array.
        let display = DisplayInfo::new(0, 3, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.cols, 0);
        assert_eq!(frame.rows, 3);
        assert!(frame.cells.is_empty());
        assert_eq!(frame.cursor, CursorOut::None);
    }

    #[test]
    fn routing_maps_visible_cells_and_drops_off_window() {
        let n = node(7);
        let doc = DocId(4);
        let mut route = RouteMap::new();
        route.push_linear(0..3, n, 10);
        route.push_browse(3..5, doc, 20);
        let cells: Vec<u8> = (1..=8).collect();
        let p = presentation(vec![region(&cells, route, Join::Space)]);
        let display = DisplayInfo::new(4, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off);
        let frame = layout(&p, &Viewport { start: 2 }, &display, &pol, &p.ui_lang);
        assert_eq!(frame.window, 2);
        assert_eq!(
            frame.route(0),
            CellRoute::Caret {
                node: n,
                offset: 12
            }
        );
        assert_eq!(frame.route(1), CellRoute::Browse { doc, offset: 20 });
        assert_eq!(frame.route(2), CellRoute::Browse { doc, offset: 21 });
        assert_eq!(frame.route(3), CellRoute::None);
    }

    #[test]
    fn cursor_styles_and_offsets() {
        let n = node(1);
        let mut route = RouteMap::new();
        route.push_linear(0..5, n, 0);
        let mut p = presentation(vec![region(&[1, 2, 3, 4, 5], route, Join::Space)]);
        p.cursor = Some(Anchor {
            region: 0,
            offset: 2,
        });
        let display = DisplayInfo::new(10, 1, 8);
        let base = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Dots78, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(base.cells[2], Cell(3 | 0xC0));
        assert_eq!(
            base.cursor,
            CursorOut::Overlay {
                cell: 2,
                mask: 0xC0
            }
        );
        assert_eq!(base.route(2), CellRoute::Caret { node: n, offset: 2 });

        let dot7 = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Dot7, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(dot7.cells[2], Cell(3 | 0x40));
        assert_eq!(
            dot7.cursor,
            CursorOut::Overlay {
                cell: 2,
                mask: 0x40
            }
        );

        let dot8 = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Dot8, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(dot8.cells[2], Cell(3 | 0x80));
        assert_eq!(
            dot8.cursor,
            CursorOut::Overlay {
                cell: 2,
                mask: 0x80
            }
        );

        let blink = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Blink, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(blink.cells[2], Cell(3));
        assert_eq!(blink.cursor, CursorOut::Server { cell: 2 });

        let off = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(off.cells[2], Cell(3));
        assert_eq!(off.cursor, CursorOut::None);
    }

    #[test]
    fn six_dot_masks_cells_disables_overlays_and_selection_masks() {
        let mut p = presentation(vec![region(
            &[0x49, 0x41, 0x83],
            RouteMap::new(),
            Join::Space,
        )]);
        p.cursor = Some(Anchor {
            region: 0,
            offset: 0,
        });
        p.selection = Some(Selection {
            region: 0,
            start: 0,
            end: 3,
        });
        let display = DisplayInfo::new(10, 1, 6);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Six, CursorStyle::Dots78, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(
            frame.cells[..3]
                .iter()
                .map(|c| c.mask())
                .collect::<Vec<_>>(),
            vec![0x09, 0x01, 0x03]
        );
        // Dot cursor style falls back to the server cursor on 6-dot.
        assert_eq!(frame.cursor, CursorOut::Server { cell: 0 });
        // With status cells on, selection is still flagged.
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Six, CursorStyle::Dots78, StatusCells::Right),
            &p.ui_lang,
        );
        assert_eq!(frame.cell(9, 0).unwrap(), Cell(STATUS_SELECTION));
    }

    #[test]
    fn selection_marks_cells_and_cursor_overlay_wins() {
        let p = presentation(vec![region(&[1, 2, 3, 4], RouteMap::new(), Join::Space)]);
        let mut p = p;
        p.cursor = Some(Anchor {
            region: 0,
            offset: 1,
        });
        p.selection = Some(Selection {
            region: 0,
            start: 1,
            end: 3,
        });
        let display = DisplayInfo::new(10, 1, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Dots78, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.cells[0], Cell(1));
        assert_eq!(frame.cells[1], Cell(2 | 0x40 | 0xC0));
        assert_eq!(frame.cells[2], Cell(3 | 0x40));
        assert_eq!(frame.cells[3], Cell(4));
        // Selection status flag takes priority over overflow when status cells are on.
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(
                EffectiveDots::Eight,
                CursorStyle::Dots78,
                StatusCells::Right,
            ),
            &p.ui_lang,
        );
        assert_eq!(frame.cell(9, 0).unwrap(), Cell(STATUS_SELECTION));
    }

    #[test]
    fn panning_clamps_and_half_page_at_least_one() {
        let cells: Vec<u8> = (0..25).map(|i| u8::try_from(i % 8).unwrap()).collect();
        let p = presentation(vec![region(&cells, RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(12, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off);
        let v0 = Viewport { start: 0 };
        let right = pan_viewport(&v0, &p, &display, &pol, PanDir::Right, PanStep::Page);
        assert_eq!(right.start, 12);
        let right2 = pan_viewport(&right, &p, &display, &pol, PanDir::Right, PanStep::Page);
        // max_start = 25 - 12 = 13; last page stays full.
        assert_eq!(right2.start, 13);
        let left = pan_viewport(&right2, &p, &display, &pol, PanDir::Left, PanStep::Cell);
        assert_eq!(left.start, 12);
        let half = pan_viewport(&v0, &p, &display, &pol, PanDir::Right, PanStep::Half);
        assert_eq!(half.start, 6);
        let half_left = pan_viewport(&half, &p, &display, &pol, PanDir::Left, PanStep::Half);
        assert_eq!(half_left.start, 0);
        let cell_left = pan_viewport(&v0, &p, &display, &pol, PanDir::Left, PanStep::Cell);
        assert_eq!(cell_left.start, 0);
        // Tiny page: half pan is at least one cell.
        let display = DisplayInfo::new(1, 1, 8);
        let half = pan_viewport(&v0, &p, &display, &pol, PanDir::Right, PanStep::Half);
        assert_eq!(half.start, 1);
        // Zero display does not move.
        let display = DisplayInfo::new(0, 0, 8);
        let zero = pan_viewport(&v0, &p, &display, &pol, PanDir::Right, PanStep::Page);
        assert_eq!(zero.start, 0);
    }

    #[test]
    fn initial_viewport_centres_cursor_past_first_page() {
        let cells: Vec<u8> = (0..30).map(|_| 1).collect();
        let mut p = presentation(vec![region(&cells, RouteMap::new(), Join::Space)]);
        p.cursor = Some(Anchor {
            region: 0,
            offset: 20,
        });
        let display = DisplayInfo::new(10, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Dots78, StatusCells::Off);
        // cursor 20 >= page 10 -> start = min(20 - 5, max_start 20) = 15.
        assert_eq!(initial_viewport(&p, &display, &pol).start, 15);
        // Cursor inside the first page -> start 0.
        p.cursor = Some(Anchor {
            region: 0,
            offset: 3,
        });
        assert_eq!(initial_viewport(&p, &display, &pol).start, 0);
        // No cursor -> start 0.
        p.cursor = None;
        assert_eq!(initial_viewport(&p, &display, &pol).start, 0);
    }

    #[test]
    fn layout_minimal_scroll_follows_cursor_and_preserves_visible_window() {
        let cells: Vec<u8> = (0..30).map(|_| 1).collect();
        let mut p = presentation(vec![region(&cells, RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(10, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Dots78, StatusCells::Off);
        // Cursor before the window scrolls left to the cursor.
        p.cursor = Some(Anchor {
            region: 0,
            offset: 4,
        });
        let frame = layout(&p, &Viewport { start: 10 }, &display, &pol, &p.ui_lang);
        assert_eq!(frame.window, 4);
        // Cursor past the window end scrolls right just enough.
        p.cursor = Some(Anchor {
            region: 0,
            offset: 15,
        });
        let frame = layout(&p, &Viewport { start: 0 }, &display, &pol, &p.ui_lang);
        assert_eq!(frame.window, 6);
        assert_eq!(frame.cells[9], Cell(1 | 0xC0));
        // Cursor already visible keeps the window unchanged.
        p.cursor = Some(Anchor {
            region: 0,
            offset: 13,
        });
        let frame = layout(&p, &Viewport { start: 10 }, &display, &pol, &p.ui_lang);
        assert_eq!(frame.window, 10);
        // Off-window cursor sets no cursor output.
        p.cursor = Some(Anchor {
            region: 0,
            offset: 2,
        });
        let frame = layout(&p, &Viewport { start: 20 }, &display, &pol, &p.ui_lang);
        // Minimal scroll brings cursor back into view.
        assert_eq!(frame.window, 2);
    }

    #[test]
    fn status_cells_reserve_columns_and_show_flags() {
        let cells: Vec<u8> = (1..=15).collect();
        let p = presentation(vec![region(&cells, RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(12, 2, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Both);
        let frame = layout(&p, &Viewport::default(), &display, &pol, &p.ui_lang);
        // 2 reserved columns -> content width 10; 15 cells -> page 20, no right overflow.
        assert_eq!(frame.cell(0, 0).unwrap(), BrailleMode::Focus.glyph());
        assert_eq!(frame.cell(0, 1).unwrap(), BrailleMode::Focus.glyph());
        assert_eq!(frame.cell(11, 0).unwrap(), Cell::BLANK);
        assert_eq!(frame.route(0), CellRoute::None);
        assert_eq!(frame.route(11), CellRoute::None);
        // Content starts at column 1.
        assert_eq!(frame.cell(1, 0).unwrap().mask(), 1);
        // Overflow right indicator when content exceeds a page.
        let long: Vec<u8> = (0..30).map(|_| 1).collect();
        let long_p = presentation(vec![region(&long, RouteMap::new(), Join::Space)]);
        let frame = layout(
            &long_p,
            &Viewport::default(),
            &display,
            &pol,
            &long_p.ui_lang,
        );
        assert_eq!(frame.cell(11, 0).unwrap(), Cell(STATUS_MORE_RIGHT));
        // Left overflow when panned to the last page.
        let frame = layout(
            &long_p,
            &Viewport { start: 10 },
            &display,
            &pol,
            &long_p.ui_lang,
        );
        assert_eq!(frame.cell(11, 0).unwrap(), Cell(STATUS_MORE_LEFT));
    }

    #[test]
    fn status_cells_suppressed_below_eight_content_columns() {
        let p = presentation(vec![region(&[1, 2], RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(8, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Left);
        // tentative content = 7 < 8 -> suppressed, content uses all 8 columns.
        let status = pol.status_layout(8);
        assert!(status.suppressed);
        assert_eq!(status.reserved, 0);
        assert_eq!(status.content_cols, 8);
        let frame = layout(&p, &Viewport::default(), &display, &pol, &p.ui_lang);
        assert_eq!(frame.cell(0, 0).unwrap().mask(), 1);
        assert_eq!(frame.cell(1, 0).unwrap().mask(), 2);
        assert_eq!(frame.cell(7, 0).unwrap(), Cell::BLANK);

        // At 9 columns left status leaves exactly 8 content columns.
        let status = pol.status_layout(9);
        assert!(!status.suppressed);
        assert_eq!(status.reserved, 1);
        assert_eq!(status.content_cols, 8);
        // Width 12 with both leaves 10 >= 8.
        let status = status_layout(StatusCells::Both, 12);
        assert!(!status.suppressed);
        assert_eq!(status.content_cols, 10);
        // Width 0 has no status cells.
        let status = status_layout(StatusCells::Both, 0);
        assert_eq!(status.reserved, 0);
        assert!(!status.suppressed);
    }

    #[test]
    fn withheld_frame_has_no_routes_cursor_or_selection() {
        let mut p = presentation(vec![region(&[1, 2, 3], RouteMap::new(), Join::Space)]);
        p.withheld = true;
        p.cursor = Some(Anchor {
            region: 0,
            offset: 1,
        });
        p.selection = Some(Selection {
            region: 0,
            start: 0,
            end: 2,
        });
        let display = DisplayInfo::new(10, 1, 8);
        let pol = policy(
            EffectiveDots::Eight,
            CursorStyle::Dots78,
            StatusCells::Right,
        );
        let frame = layout(&p, &Viewport::default(), &display, &pol, &p.ui_lang);
        assert!(frame.routes.iter().all(|r| *r == CellRoute::None));
        assert_eq!(frame.cursor, CursorOut::None);
        // No selection mask applied (dot 7 absent from cell 0), status shows withheld x.
        assert_eq!(frame.cell(0, 0).unwrap(), Cell(1));
        assert_eq!(frame.cell(9, 0).unwrap(), Cell(STATUS_WITHHELD));
    }

    #[test]
    fn flash_status_takes_priority_over_selection_and_overflow() {
        let mut p = presentation(vec![region(&[1], RouteMap::new(), Join::Space)]);
        p.flash = true;
        p.selection = Some(Selection {
            region: 0,
            start: 0,
            end: 1,
        });
        let display = DisplayInfo::new(10, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Left);
        let frame = layout(&p, &Viewport::default(), &display, &pol, &p.ui_lang);
        // Left cell is mode glyph, no right flag column with Left only.
        assert_eq!(frame.cell(0, 0).unwrap(), BrailleMode::Focus.glyph());
        let pol_right = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Right);
        let frame = layout(&p, &Viewport::default(), &display, &pol_right, &p.ui_lang);
        assert_eq!(frame.cell(9, 0).unwrap(), Cell(STATUS_FLASH));
    }

    #[test]
    fn status_mode_follows_presentation_kind_and_policy() {
        let mut p = presentation(vec![region(&[1], RouteMap::new(), Join::Space)]);
        p.kind = PresentKind::Review;
        let display = DisplayInfo::new(10, 1, 8);
        let pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Left);
        let frame = layout(&p, &Viewport::default(), &display, &pol, &p.ui_lang);
        assert_eq!(frame.cell(0, 0).unwrap(), BrailleMode::Review.glyph());
        p.kind = PresentKind::Notice;
        p.flash = true;
        let pol_browse = LayoutPolicy::new(
            EffectiveDots::Eight,
            CursorStyle::Off,
            StatusCells::Left,
            0,
            BrailleMode::Browse,
        );
        let frame = layout(&p, &Viewport::default(), &display, &pol_browse, &p.ui_lang);
        assert_eq!(frame.cell(0, 0).unwrap(), BrailleMode::Browse.glyph());
    }

    #[test]
    fn configured_display_size_leaves_hardware_padding_blank() {
        let p = presentation(vec![region(&[1, 2, 3], RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(20, 1, 8);
        let mut pol = policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off);
        pol.display_size = 12;
        let frame = layout(&p, &Viewport::default(), &display, &pol, &p.ui_lang);
        assert_eq!(frame.cols, 20);
        assert_eq!(frame.cells.len(), 20);
        assert_eq!(frame.cell(2, 0).unwrap().mask(), 3);
        assert!(frame.cells[12..].iter().all(|c| c.is_blank()));
        // Routes never exist on padding columns.
        assert_eq!(frame.route(12), CellRoute::None);
    }

    #[test]
    fn presentation_with_empty_regions_join_blank() {
        let a = region(&[1], RouteMap::new(), Join::Space);
        let b = region(&[], RouteMap::new(), Join::Space);
        let c = region(&[2], RouteMap::new(), Join::Space);
        let p = presentation(vec![a, b, c]);
        // region a (1) + join (1) + region b (0) + join (1) + region c (1) = 4.
        assert_eq!(content_length(&p), 4);
        let display = DisplayInfo::new(10, 1, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.cell(0, 0).unwrap().mask(), 1);
        assert!(frame.cell(1, 0).unwrap().is_blank());
        assert!(frame.cell(2, 0).unwrap().is_blank());
        assert_eq!(frame.cell(3, 0).unwrap().mask(), 2);
    }

    #[test]
    fn hostile_display_dimensions_are_clamped() {
        let p = presentation(vec![region(&[1], RouteMap::new(), Join::Space)]);
        let display = DisplayInfo::new(4096, 4096, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        assert_eq!(frame.cols, MAX_DISPLAY_COLS);
        assert!(frame.rows <= MAX_DISPLAY_ROWS);
        assert!(frame.cells.len() <= MAX_FRAME_CELLS);
        assert_eq!(
            frame.cells.len(),
            usize::from(frame.cols) * usize::from(frame.rows)
        );
    }

    #[test]
    fn route_absent_on_join_separator_and_unmapped_region() {
        let n = node(5);
        let mut route = RouteMap::new();
        route.push_linear(0..1, n, 0);
        let a = region(&[1], route, Join::Space);
        let mut unmapped = region(&[2, 3], RouteMap::new(), Join::Space);
        unmapped.mapping_valid = false;
        unmapped.cell_src.clear();
        unmapped.src_cell.clear();
        let p = presentation(vec![a, unmapped]);
        let display = DisplayInfo::new(10, 1, 8);
        let frame = layout(
            &p,
            &Viewport::default(),
            &display,
            &policy(EffectiveDots::Eight, CursorStyle::Off, StatusCells::Off),
            &p.ui_lang,
        );
        // Logical: cell 0 = region a; cell 1 = join blank; cells 2,3 = unmapped region.
        assert_eq!(frame.route(0), CellRoute::Caret { node: n, offset: 0 });
        assert_eq!(frame.route(1), CellRoute::None);
        assert_eq!(frame.route(2), CellRoute::None);
        assert_eq!(frame.route(3), CellRoute::None);
    }
}
