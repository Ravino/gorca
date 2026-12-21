// SPDX-License-Identifier: GPL-3.0-or-later
//! Translation seam between the pure braille crate and liblouis (ADR-0009 sections 3.1 and 5.2).
//!
//! Slice 0.4a ships the types, the position-mapping validation and a deterministic built-in
//! *identity/computer-braille* translator (one source scalar to one cell, no contractions).
//! The real liblouis translator lives in the helper in slice 0.4b and implements [`Translator`].

use std::fmt;
use std::sync::Arc;

use gorca_model::Epoch;

use crate::cell::Cell;
use crate::present::{
    Anchor, BraillePresentation, Join, LangTag, MAX_REGION_SCALARS, PresentId, PresentKind,
    RouteMap, Selection, scalar_len_u32,
};
use crate::tables::{BrailleKind, SourceKind, TablePolicy};

/// liblouis-compatible `lou_translate` mode bits (ADR-0009 section 5.2, platform fact P-7).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TranslateFlags(u32);

impl TranslateFlags {
    /// `noContractions` (1).
    pub const NO_CONTRACTIONS: u32 = 1;
    /// `compbrlAtCursor` (2).
    pub const COMPBRL_AT_CURSOR: u32 = 2;
    /// `dotsIO` (4).
    pub const DOTS_IO: u32 = 4;
    /// `compbrlLeftCursor` (32).
    pub const COMPBRL_LEFT_CURSOR: u32 = 32;
    /// `ucBrl` (64).
    pub const UC_BRL: u32 = 64;
    /// `noUndefined` (128).
    pub const NO_UNDEFINED: u32 = 128;

    /// Empty flags.
    #[must_use]
    pub const fn empty() -> TranslateFlags {
        TranslateFlags(0)
    }

    /// `dotsIO` only (the default; every translation call uses it).
    #[must_use]
    pub const fn dots_io() -> TranslateFlags {
        TranslateFlags(TranslateFlags::DOTS_IO)
    }

    /// The raw liblouis mode bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// True when all bits of `flag` are set.
    #[must_use]
    pub const fn contains(self, flag: u32) -> bool {
        self.0 & flag == flag
    }

    /// Return a copy with `flag` set.
    #[must_use]
    pub const fn with(self, flag: u32) -> TranslateFlags {
        TranslateFlags(self.0 | flag)
    }

    /// Set `flag` in place.
    pub fn insert(&mut self, flag: u32) {
        self.0 |= flag;
    }
}

impl Default for TranslateFlags {
    fn default() -> Self {
        TranslateFlags::dots_io()
    }
}

impl fmt::Display for TranslateFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:x}", self.0)
    }
}

/// One translation job: a bounded region text with a resolved table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranslateJob {
    /// Table file name chosen by [`TablePolicy::resolve`].
    pub table: Arc<str>,
    /// Translation mode flags.
    pub flags: TranslateFlags,
    /// Redacted source text.
    pub text: Arc<str>,
    /// Optional input cursor scalar offset (`cursorPos`).
    pub cursor: Option<u32>,
}

impl TranslateJob {
    /// A job with `dotsIO` flags and no cursor.
    #[must_use]
    pub fn new(table: impl Into<Arc<str>>, text: impl Into<Arc<str>>) -> TranslateJob {
        TranslateJob {
            table: table.into(),
            flags: TranslateFlags::default(),
            text: text.into(),
            cursor: None,
        }
    }

    /// Set the flags.
    #[must_use]
    pub fn with_flags(mut self, flags: TranslateFlags) -> TranslateJob {
        self.flags = flags;
        self
    }

    /// Set the input cursor scalar offset.
    #[must_use]
    pub fn with_cursor(mut self, cursor: Option<u32>) -> TranslateJob {
        self.cursor = cursor;
        self
    }
}

/// Raw output of one translator call (from liblouis or the built-in translator).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TranslateOut {
    /// Output cells (before effective 6-dot masking and overlays).
    pub cells: Vec<Cell>,
    /// Per output cell: source scalar offset (`inputPos`).
    pub cell_src: Vec<u32>,
    /// Per source scalar: output cell offset (`outputPos`).
    pub src_cell: Vec<u32>,
    /// Number of source scalars (the validated `inlen`).
    pub src_len: u32,
    /// Output cell of the requested input cursor (`cursorPos`), if any.
    pub cursor: Option<u32>,
    /// Output bits for dots 9..=15 that were truncated.
    pub dots_overflow: u32,
}

/// A translation failure.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TranslateError {
    /// A `dotsIO` widechar lacked `LOU_DOTS`.
    #[error("translation output word 0x{word:04x} at cell {index} is not a dots pattern")]
    BadOutput {
        /// Output cell index.
        index: u32,
        /// Offending word.
        word: u32,
    },
    /// Position arrays failed validation.
    #[error("translation produced an invalid position mapping")]
    InvalidMapping,
    /// The input exceeded the per-region scalar cap.
    #[error("translation input has {scalars} scalars, above the {MAX_REGION_SCALARS} cap")]
    InputTooLarge {
        /// Input scalar count.
        scalars: u32,
    },
    /// The table is not available.
    #[error("braille table is not available: {table}")]
    TableUnavailable {
        /// Requested table name.
        table: String,
    },
}

/// The translation abstraction implemented by liblouis in the helper (0.4b) and by the built-in
/// [`IdentityTranslator`] for pure tests and seam wiring.
pub trait Translator {
    /// Translate one bounded region.
    fn translate(&self, job: &TranslateJob) -> Result<TranslateOut, TranslateError>;

    /// Validate that a table exists and parses. The built-in translator accepts every name.
    fn check_table(&self, _table: &str) -> bool {
        true
    }
}

/// Validate liblouis position arrays against ADR-0009 section 5.2.
///
/// * `cell_src` and `src_cell` lengths match the output and input lengths;
/// * `inputPos` (`cell_src`) is within `0..=src_len`, non-decreasing and steps by 0 or 1 when
///   the table is uncontracted;
/// * `outputPos` (`src_cell`) is within `0..=out_len`.
#[must_use]
pub fn validate_mapping(
    out_len: usize,
    cell_src: &[u32],
    src_cell: &[u32],
    src_len: u32,
    contracted: bool,
) -> bool {
    if cell_src.len() != out_len || src_cell.len() != usize::try_from(src_len).unwrap_or(usize::MAX)
    {
        return false;
    }
    let out_limit = u32::try_from(out_len).unwrap_or(u32::MAX);
    let mut prev: Option<u32> = None;
    for &pos in cell_src {
        if pos > src_len {
            return false;
        }
        if let Some(p) = prev {
            if pos < p {
                return false;
            }
            if !contracted && pos > p.saturating_add(1) {
                return false;
            }
        }
        prev = Some(pos);
    }
    src_cell.iter().all(|&pos| pos <= out_limit)
}

/// One translated region with validated source/cell mappings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranslatedRegion {
    /// Output cells (before effective 6-dot masking and overlays).
    pub cells: Vec<Cell>,
    /// Per output cell: source scalar offset; empty when the mapping was dropped.
    pub cell_src: Vec<u32>,
    /// Per source scalar: output cell offset; empty when the mapping was dropped.
    pub src_cell: Vec<u32>,
    /// Number of source scalars in the region text.
    pub src_len: u32,
    /// Routing spans of the region.
    pub route: RouteMap,
    /// How this region joins the previous one.
    pub join: Join,
    /// False when the position mapping was invalid and dropped (cells are kept).
    pub mapping_valid: bool,
}

impl TranslatedRegion {
    /// A region with no cells (used for an empty or failed region).
    #[must_use]
    pub fn empty(join: Join) -> TranslatedRegion {
        TranslatedRegion {
            cells: Vec::new(),
            cell_src: Vec::new(),
            src_cell: Vec::new(),
            src_len: 0,
            route: RouteMap::new(),
            join,
            mapping_valid: true,
        }
    }

    /// Build a region from raw translator output, dropping an invalid position mapping while
    /// keeping the cells.
    #[must_use]
    pub fn from_out(
        out: TranslateOut,
        src_len: u32,
        contracted: bool,
        route: RouteMap,
        join: Join,
    ) -> TranslatedRegion {
        let valid = out.src_len == src_len
            && validate_mapping(
                out.cells.len(),
                &out.cell_src,
                &out.src_cell,
                src_len,
                contracted,
            );
        if valid {
            TranslatedRegion {
                cells: out.cells,
                cell_src: out.cell_src,
                src_cell: out.src_cell,
                src_len,
                route,
                join,
                mapping_valid: true,
            }
        } else {
            TranslatedRegion {
                cells: out.cells,
                cell_src: Vec::new(),
                src_cell: Vec::new(),
                src_len,
                route,
                join,
                mapping_valid: false,
            }
        }
    }

    /// Convert a source scalar anchor to an output cell (ADR-0009 section 4.4).
    ///
    /// An anchor inside a contraction maps to the contraction's first cell (from `outputPos`);
    /// an anchor at or past `src_len` maps to the last cell when the region is non-empty. `None`
    /// when the region is empty or its position mapping was dropped.
    #[must_use]
    pub fn src_cell(&self, offset: u32) -> Option<u32> {
        if self.cells.is_empty() || !self.mapping_valid {
            return None;
        }
        let last = u32::try_from(self.cells.len() - 1).unwrap_or(u32::MAX);
        if self.src_len == 0 || offset >= self.src_len {
            return Some(last);
        }
        let cell = *self.src_cell.get(usize::try_from(offset).ok()?)?;
        if usize::try_from(cell).ok()? >= self.cells.len() {
            return None;
        }
        Some(cell)
    }

    /// Resolve a routed hit on output cell `cell_index` to a [`crate::present::CellRoute`].
    #[must_use]
    pub fn route_at_cell(&self, cell_index: usize) -> crate::present::CellRoute {
        if !self.mapping_valid || cell_index >= self.cells.len() {
            return crate::present::CellRoute::None;
        }
        let Some(&scalar) = self.cell_src.get(cell_index) else {
            return crate::present::CellRoute::None;
        };
        if scalar > self.src_len {
            return crate::present::CellRoute::None;
        }
        self.route.resolve(scalar)
    }
}

/// Counters collected while translating a presentation (ADR-0009 sections 4.2, 5.1, 5.2 and 6.3).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TranslateStats {
    /// Truncated output bits for dots 9..=15.
    pub dots_overflow: u32,
    /// Regions whose position mapping was invalid and dropped.
    pub map_invalid: u32,
    /// Presentation/region/route truncation count (`present_truncated`).
    pub present_truncated: u32,
    /// Computer requests that fell back to a literary table on 6-dot (`table_dots_fallback`).
    pub table_dots_fallback: u32,
    /// Long words split at the scalar cap (`long_word_split`).
    pub long_word_split: u32,
    /// Regions whose translation failed (`translate_bad_output`).
    pub translate_bad_output: u32,
}

/// Cached translation of a presentation; panning and cursor moves re-run only layout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranslatedPresentation {
    /// Presentation identifier.
    pub id: PresentId,
    /// Cancellation epoch.
    pub epoch: Epoch,
    /// Presentation kind.
    pub kind: PresentKind,
    /// Translated regions in presentation order.
    pub regions: smallvec::SmallVec<[TranslatedRegion; 4]>,
    /// Cursor anchor in source region scalars.
    pub cursor: Option<Anchor>,
    /// Selection anchor in source region scalars.
    pub selection: Option<Selection>,
    /// Whole-secret marker presentation.
    pub withheld: bool,
    /// Flash presentation.
    pub flash: bool,
    /// UI language.
    pub ui_lang: LangTag,
    /// Translation counters.
    pub stats: TranslateStats,
}

/// Translate every region of a presentation (ADR-0009 sections 4.2, 5 and 6.3).
///
/// The presentation is normalised with [`BraillePresentation::apply_limits`] first. A region
/// whose translation fails becomes an empty region, clears its route and increments
/// `translate_bad_output`; the helper replaces it with the localized marker. The built-in
/// `source` argument is the `StyleHint::Auto` source-kind fallback; callers that set explicit
/// region style hints pass [`SourceKind::Prose`].
#[must_use]
pub fn translate_presentation(
    presentation: &BraillePresentation,
    translator: &dyn Translator,
    policy: &TablePolicy,
    source: SourceKind,
) -> TranslatedPresentation {
    let mut normalized = presentation.clone();
    let mut stats = TranslateStats {
        present_truncated: normalized.apply_limits(),
        ..TranslateStats::default()
    };
    let mut regions = smallvec::SmallVec::with_capacity(normalized.regions.len());
    for (index, region) in normalized.regions.iter().enumerate() {
        let lang = region
            .lang
            .clone()
            .unwrap_or_else(|| normalized.ui_lang.clone());
        let choice = policy.resolve(&lang, region.style, source);
        if choice.dots_fallback {
            stats.table_dots_fallback = stats.table_dots_fallback.saturating_add(1);
        }
        let region_cursor = normalized
            .cursor
            .and_then(|anchor| (usize::from(anchor.region) == index).then_some(anchor.offset));
        let mut flags = TranslateFlags::default();
        if choice.kind == BrailleKind::Literary && choice.contracted && region_cursor.is_some() {
            flags.insert(TranslateFlags::COMPBRL_AT_CURSOR);
        }
        let job = TranslateJob {
            table: Arc::from(choice.table.as_str()),
            flags,
            text: region.text.clone(),
            cursor: region_cursor,
        };
        if let Ok(out) = translator.translate(&job) {
            stats.dots_overflow = stats.dots_overflow.saturating_add(out.dots_overflow);
            let src_len = scalar_len_u32(&region.text);
            let translated = TranslatedRegion::from_out(
                out,
                src_len,
                choice.contracted,
                region.route.clone(),
                region.join,
            );
            if !translated.mapping_valid {
                stats.map_invalid = stats.map_invalid.saturating_add(1);
            }
            regions.push(translated);
        } else {
            stats.translate_bad_output = stats.translate_bad_output.saturating_add(1);
            regions.push(TranslatedRegion::empty(region.join));
        }
    }
    TranslatedPresentation {
        id: normalized.id,
        epoch: normalized.epoch,
        kind: normalized.kind,
        regions,
        cursor: normalized.cursor,
        selection: normalized.selection,
        withheld: normalized.withheld,
        flash: normalized.flash,
        ui_lang: normalized.ui_lang,
        stats,
    }
}

/// Built-in deterministic computer-braille translator: one source scalar to one cell.
///
/// It maps ASCII printable characters through verified verified computer braille tables
/// (`en-us-comp8.ctb` for non-`ru` tables, `ru.ctb` for `ru*` tables), Cyrillic letters through
/// `ru.ctb`, Unicode braille pattern scalars (`U+2800..=U+28FF`) directly to their mask, and
/// anything else to the `?` cell (`0x39`). It is the pure seam used before liblouis (0.4b) and
/// by tests; it does not replace liblouis literary or contracted tables.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct IdentityTranslator;

impl IdentityTranslator {
    /// A new built-in translator.
    #[must_use]
    pub const fn new() -> IdentityTranslator {
        IdentityTranslator
    }
}

const EN_ASCII: [u8; 95] = [
    0x00, 0x2E, 0x10, 0x3C, 0x2B, 0x29, 0x2F, 0x04, 0x37, 0x3E, 0x21, 0x2C, 0x20, 0x24, 0x28, 0x0C,
    0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14, 0x31, 0x30, 0x23, 0x3F, 0x1C, 0x39,
    0x48, 0x41, 0x43, 0x49, 0x59, 0x51, 0x4B, 0x5B, 0x53, 0x4A, 0x5A, 0x45, 0x47, 0x4D, 0x5D, 0x55,
    0x4F, 0x5F, 0x57, 0x4E, 0x5E, 0x65, 0x67, 0x7A, 0x6D, 0x7D, 0x75, 0x6A, 0x73, 0x7B, 0x58, 0x38,
    0x08, 0x01, 0x03, 0x09, 0x19, 0x11, 0x0B, 0x1B, 0x13, 0x0A, 0x1A, 0x05, 0x07, 0x0D, 0x1D, 0x15,
    0x0F, 0x1F, 0x17, 0x0E, 0x1E, 0x25, 0x27, 0x3A, 0x2D, 0x3D, 0x35, 0x2A, 0x33, 0x3B, 0x18,
];

const RU_ASCII: [u8; 95] = [
    0x00, 0x10, 0x08, 0x3C, 0x68, 0x29, 0xEF, 0x48, 0x23, 0x1C, 0x54, 0x56, 0x20, 0x24, 0x04, 0x0C,
    0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14, 0x28, 0x46, 0x30, 0x3F, 0x18, 0x39,
    0x5C, 0xC1, 0xC3, 0xC9, 0xD9, 0xD1, 0xCB, 0xDB, 0xD3, 0xCA, 0xDA, 0xC5, 0xC7, 0xCD, 0xDD, 0xD5,
    0xCF, 0xDF, 0xD7, 0xCE, 0xDE, 0xE5, 0xE7, 0xFA, 0xED, 0xFD, 0xF5, 0xF7, 0xCC, 0xFE, 0xD8, 0x38,
    0x2C, 0x81, 0x83, 0x89, 0x99, 0x91, 0x8B, 0x9B, 0x93, 0x8A, 0x9A, 0x85, 0x87, 0x8D, 0x9D, 0x95,
    0x8F, 0x9F, 0x97, 0x8E, 0x9E, 0xA5, 0xA7, 0xBA, 0xAD, 0xBD, 0xB5, 0xE3, 0x78, 0xDC, 0x3B,
];

const RU_UPPER: [u8; 32] = [
    0x41, 0x43, 0x7A, 0x5B, 0x59, 0x51, 0x5A, 0x75, 0x4A, 0x6F, 0x45, 0x47, 0x4D, 0x5D, 0x55, 0x4F,
    0x57, 0x4E, 0x5E, 0x65, 0x4B, 0x53, 0x49, 0x5F, 0x71, 0x6D, 0x77, 0x6E, 0x7E, 0x6A, 0x73, 0x6B,
];

const RU_LOWER: [u8; 32] = [
    0x01, 0x03, 0x3A, 0x1B, 0x19, 0x11, 0x1A, 0x35, 0x0A, 0x2F, 0x05, 0x07, 0x0D, 0x1D, 0x15, 0x0F,
    0x17, 0x0E, 0x1E, 0x25, 0x0B, 0x13, 0x09, 0x1F, 0x31, 0x2D, 0x37, 0x2E, 0x3E, 0x2A, 0x33, 0x2B,
];

/// The replacement cell: the `?` pattern shared by the English and Russian computer tables.
const REPLACEMENT: Cell = Cell(0x39);

fn is_russian_table(table: &str) -> bool {
    table.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("ru"))
}

fn map_scalar(c: char, russian: bool) -> Cell {
    if let Some(cell) = Cell::from_char(c) {
        return cell;
    }
    let code = c as u32;
    if (0x20..=0x7E).contains(&code) {
        let idx = usize::try_from(code - 0x20).unwrap_or(0);
        let table = if russian { &RU_ASCII } else { &EN_ASCII };
        return Cell(table[idx]);
    }
    match code {
        0x0410..=0x042F => {
            let idx = usize::try_from(code - 0x0410).unwrap_or(31);
            Cell(RU_UPPER[idx])
        }
        0x0430..=0x044F => {
            let idx = usize::try_from(code - 0x0430).unwrap_or(31);
            Cell(RU_LOWER[idx])
        }
        0x0401 => Cell(0x61),
        0x0451 => Cell(0x21),
        _ => REPLACEMENT,
    }
}

impl Translator for IdentityTranslator {
    fn translate(&self, job: &TranslateJob) -> Result<TranslateOut, TranslateError> {
        let scalars: Vec<char> = job.text.chars().collect();
        let src_len = u32::try_from(scalars.len())
            .map_err(|_| TranslateError::InputTooLarge { scalars: u32::MAX })?;
        if scalars.len() > MAX_REGION_SCALARS {
            return Err(TranslateError::InputTooLarge { scalars: src_len });
        }
        let russian = is_russian_table(&job.table);
        let mut cells = Vec::with_capacity(scalars.len());
        let mut cell_src = Vec::with_capacity(scalars.len());
        let mut src_cell = Vec::with_capacity(scalars.len());
        for (index, ch) in scalars.iter().enumerate() {
            let i = u32::try_from(index).unwrap_or(u32::MAX);
            cells.push(map_scalar(*ch, russian));
            cell_src.push(i);
            src_cell.push(i);
        }
        let out_len = u32::try_from(cells.len()).unwrap_or(u32::MAX);
        let cursor = job.cursor.and_then(|c| {
            if cells.is_empty() {
                None
            } else if c >= src_len {
                Some(out_len.saturating_sub(1))
            } else {
                Some(c.min(out_len.saturating_sub(1)))
            }
        });
        Ok(TranslateOut {
            cells,
            cell_src,
            src_cell,
            src_len,
            cursor,
            dots_overflow: 0,
        })
    }
}

/// Extract a liblouis output word into a cell and overflow counter (ADR-0009 section 5.2).
pub fn dot_word_to_cell(
    word: u32,
    index: u32,
    stats: &mut TranslateStats,
) -> Result<Cell, TranslateError> {
    let Some((cell, overflow)) = Cell::from_lou_dots(word) else {
        return Err(TranslateError::BadOutput { index, word });
    };
    if overflow {
        stats.dots_overflow = stats.dots_overflow.saturating_add(1);
    }
    Ok(cell)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::present::StyleHint;
    use crate::tables::TableOverride;

    #[test]
    fn flags_mapping_and_defaults() {
        assert_eq!(TranslateFlags::default(), TranslateFlags::dots_io());
        assert_eq!(TranslateFlags::dots_io().bits(), 4);
        assert_eq!(TranslateFlags::empty().bits(), 0);
        let f = TranslateFlags::default()
            .with(TranslateFlags::COMPBRL_AT_CURSOR)
            .with(TranslateFlags::NO_UNDEFINED);
        assert!(f.contains(TranslateFlags::DOTS_IO));
        assert!(f.contains(TranslateFlags::COMPBRL_AT_CURSOR));
        assert!(f.contains(TranslateFlags::NO_UNDEFINED));
        assert!(!f.contains(TranslateFlags::NO_CONTRACTIONS));
        let mut g = TranslateFlags::default();
        g.insert(TranslateFlags::UC_BRL);
        assert!(g.contains(TranslateFlags::UC_BRL));
    }

    #[test]
    fn mapping_validation_rules() {
        // Consistent uncontracted map: cell_src steps by 1.
        assert!(validate_mapping(3, &[0, 1, 2], &[0, 1, 2], 3, false));
        // Repeated inputPos (cap sign + letter) is allowed with step 0.
        assert!(validate_mapping(2, &[0, 0], &[0, 1], 2, false));
        assert!(validate_mapping(2, &[0, 0], &[0, 1], 2, true));
        // Uncontracted step > 1 rejected.
        assert!(!validate_mapping(2, &[0, 2], &[0, 1], 3, false));
        // Contracted jump forward accepted, backward rejected.
        assert!(validate_mapping(1, &[0], &[0, 0, 0, 0], 4, true));
        assert!(!validate_mapping(2, &[1, 0], &[0, 1], 2, true));
        // Length mismatches and out-of-range values rejected.
        assert!(!validate_mapping(2, &[0], &[0, 1], 2, false));
        assert!(!validate_mapping(2, &[0, 1], &[0], 2, false));
        assert!(!validate_mapping(1, &[4], &[0], 3, false));
        assert!(!validate_mapping(2, &[0, 1], &[0, 3], 2, false));
        // outputPos == out_len is allowed by the ADR validation rule.
        assert!(validate_mapping(2, &[0, 1], &[2, 1], 2, false));
    }

    #[test]
    fn invalid_mapping_drops_positions_keeps_cells_and_routes_disabled() {
        let route = RouteMap::new();
        let out = TranslateOut {
            cells: vec![Cell(1), Cell(3)],
            cell_src: vec![5, 1],
            src_cell: vec![0, 1],
            src_len: 2,
            cursor: None,
            dots_overflow: 0,
        };
        let region = TranslatedRegion::from_out(out, 2, false, route, Join::Space);
        assert_eq!(region.cells, vec![Cell(1), Cell(3)]);
        assert!(!region.mapping_valid);
        assert!(region.cell_src.is_empty());
        assert!(region.src_cell.is_empty());
        assert_eq!(region.src_cell(0), None);
        assert_eq!(region.route_at_cell(0), crate::present::CellRoute::None);
    }

    #[test]
    fn identity_translator_latin_and_cyrillic() {
        let en = IdentityTranslator::new();
        let out = en
            .translate(&TranslateJob::new("en-us-comp8.ctb", "Hi"))
            .unwrap();
        // H = h (0x13) + dot 7, i = 0x0A.
        assert_eq!(out.cells, vec![Cell(0x53), Cell(0x0A)]);
        assert_eq!(out.cell_src, vec![0, 1]);
        assert_eq!(out.src_cell, vec![0, 1]);
        assert_eq!(out.src_len, 2);
        assert_eq!(out.dots_overflow, 0);

        let ru = en
            .translate(&TranslateJob::new("ru.ctb", "Привет мир"))
            .unwrap();
        assert_eq!(ru.src_len, 10);
        assert_eq!(ru.cells.len(), 10);
        // 'П' is 'п' (0x0F) with dot 7 (0x40).
        assert_eq!(ru.cells[0], Cell(0x4F));
        assert_eq!(ru.cells[6], Cell::BLANK);
        assert_eq!(ru.cell_src, (0..10).collect::<Vec<_>>());
        // Latin letters in ru.ctb carry dot 8.
        let latin_ru = en.translate(&TranslateJob::new("ru.ctb", "a")).unwrap();
        assert_eq!(latin_ru.cells, vec![Cell(0x81)]);
        // Cyrillic uppercase across the alphabet.
        let caps = en
            .translate(&TranslateJob::new(
                "ru.ctb",
                "АБВГДЕЁЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ",
            ))
            .unwrap();
        assert_eq!(caps.cells.len(), 33);
        assert_eq!(caps.cells[0], Cell(0x41));
        assert_eq!(caps.cells[6], Cell(0x61));
        // Unicode braille passthrough and unknown replacement.
        let uni = en
            .translate(&TranslateJob::new("en-us-comp8.ctb", "\u{2801}é"))
            .unwrap();
        assert_eq!(uni.cells, vec![Cell(0x01), Cell(0x39)]);
    }

    #[test]
    fn identity_cursor_and_bounds() {
        let en = IdentityTranslator::new();
        let job = TranslateJob::new("en-us-comp8.ctb", "abc").with_cursor(Some(1));
        let out = en.translate(&job).unwrap();
        assert_eq!(out.cursor, Some(1));
        let job = TranslateJob::new("en-us-comp8.ctb", "abc").with_cursor(Some(3));
        assert_eq!(en.translate(&job).unwrap().cursor, Some(2));
        let job = TranslateJob::new("en-us-comp8.ctb", "").with_cursor(Some(0));
        assert_eq!(en.translate(&job).unwrap().cursor, None);
        let long = "a".repeat(MAX_REGION_SCALARS + 1);
        assert!(matches!(
            en.translate(&TranslateJob::new("en-us-comp8.ctb", long)),
            Err(TranslateError::InputTooLarge { .. })
        ));
    }

    #[test]
    fn anchor_to_cell_mapping_with_contraction() {
        // "the" (3 scalars) contracts to one cell at 0, followed by "cat" (3 cells).
        let out = TranslateOut {
            cells: vec![Cell(0x1E), Cell(0x09), Cell(0x01), Cell(0x1E)],
            cell_src: vec![0, 3, 4, 5],
            src_cell: vec![0, 0, 0, 1, 2, 3],
            src_len: 6,
            cursor: None,
            dots_overflow: 0,
        };
        let region = TranslatedRegion::from_out(out, 6, true, RouteMap::new(), Join::Space);
        assert!(region.mapping_valid);
        assert_eq!(region.src_cell(0), Some(0));
        assert_eq!(region.src_cell(1), Some(0));
        assert_eq!(region.src_cell(2), Some(0));
        assert_eq!(region.src_cell(3), Some(1));
        assert_eq!(region.src_cell(5), Some(3));
        assert_eq!(region.src_cell(6), Some(3));
        assert_eq!(region.src_cell(99), Some(3));
    }

    #[test]
    fn translate_presentation_uses_policy_and_tracks_counters() {
        let mut cfg = crate::config::BrailleConfig {
            ui_lang: LangTag::from_tag("ru"),
            table: TableOverride::default(),
            ..crate::config::BrailleConfig::default()
        };
        cfg.sanitize();
        let policy = TablePolicy::from_config(&cfg, 8);
        let mut empty_route = RouteMap::new();
        // Build a region longer than the 4096 scalar cap to exercise truncation.
        let long = "я".repeat(MAX_REGION_SCALARS + 5);
        empty_route.push_fixed(
            0..5,
            gorca_model::NodeKey {
                app: gorca_model::AppId {
                    connector: gorca_model::ConnectorId(1),
                    serial: 1,
                },
                local: gorca_model::LocalId(1),
            },
            0,
        );
        let p = BraillePresentation::new(
            PresentId(1),
            gorca_model::Epoch(1),
            PresentKind::Focus,
            LangTag::from_tag("ru"),
            [crate::present::Region::new(long).with_route(empty_route)],
        );
        let translated =
            translate_presentation(&p, &IdentityTranslator, &policy, SourceKind::Prose);
        assert_eq!(translated.stats.present_truncated, 5);
        assert_eq!(translated.regions[0].cells.len(), MAX_REGION_SCALARS);
        assert_eq!(translated.regions[0].route.spans()[0].src, 0..5);
    }

    #[test]
    fn translate_presentation_counts_failures_and_dots_fallback() {
        #[derive(Debug)]
        struct Failing;
        impl Translator for Failing {
            fn translate(&self, _job: &TranslateJob) -> Result<TranslateOut, TranslateError> {
                Err(TranslateError::BadOutput { index: 0, word: 1 })
            }
        }
        let mut cfg = crate::config::BrailleConfig {
            ui_lang: LangTag::from_tag("en"),
            ..crate::config::BrailleConfig::default()
        };
        cfg.sanitize();
        let policy = TablePolicy::from_config(&cfg, 6);
        let mut route = RouteMap::new();
        route.push_linear(
            0..1,
            gorca_model::NodeKey {
                app: gorca_model::AppId {
                    connector: gorca_model::ConnectorId(1),
                    serial: 1,
                },
                local: gorca_model::LocalId(2),
            },
            0,
        );
        let p = BraillePresentation::new(
            PresentId(1),
            gorca_model::Epoch(1),
            PresentKind::Focus,
            LangTag::from_tag("en"),
            [crate::present::Region::new("x")
                .with_style(StyleHint::Computer)
                .with_route(route)],
        );
        let translated = translate_presentation(&p, &Failing, &policy, SourceKind::Prose);
        assert_eq!(translated.stats.table_dots_fallback, 1);
        assert_eq!(translated.stats.translate_bad_output, 1);
        assert!(translated.regions[0].cells.is_empty());
        assert!(translated.regions[0].route.is_empty());
    }

    #[test]
    fn dot_word_to_cell_reports_overflow_and_bad_words() {
        let mut stats = TranslateStats::default();
        let cell = dot_word_to_cell(0x8000 | 0x0101, 0, &mut stats).unwrap();
        assert_eq!(cell, Cell(0x01));
        assert_eq!(stats.dots_overflow, 1);
        assert!(matches!(
            dot_word_to_cell(0x0001, 3, &mut stats),
            Err(TranslateError::BadOutput { index: 3, word: 1 })
        ));
        assert_eq!(stats.dots_overflow, 1);
    }
}
