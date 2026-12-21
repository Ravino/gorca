// SPDX-License-Identifier: GPL-3.0-or-later
//! The 8-dot braille cell model (ADR-0009 section 4.1).
//!
//! A [`Cell`] is one ISO/TR 11548-1 byte: bit 0 is dot 1, bit 7 is dot 8. That is the same
//! numbering as liblouis `LOU_DOT_*` and `brlapi_writeDots`, so the hot path needs no
//! conversion.

/// Bit mask of dot 1.
pub const DOT1: u8 = 0x01;
/// Bit mask of dot 2.
pub const DOT2: u8 = 0x02;
/// Bit mask of dot 3.
pub const DOT3: u8 = 0x04;
/// Bit mask of dot 4.
pub const DOT4: u8 = 0x08;
/// Bit mask of dot 5.
pub const DOT5: u8 = 0x10;
/// Bit mask of dot 6.
pub const DOT6: u8 = 0x20;
/// Bit mask of dot 7.
pub const DOT7: u8 = 0x40;
/// Bit mask of dot 8.
pub const DOT8: u8 = 0x80;
/// The six-dot mask: dots 1..=6, used on effective 6-dot displays.
pub const DOTS_6_MASK: u8 = 0x3F;
/// The eight-dot mask.
pub const DOTS_8_MASK: u8 = 0xFF;

/// liblouis `LOU_DOTS`: set on every output word that carries a dot pattern.
pub const LOU_DOTS: u32 = 0x8000;

/// One braille cell: bits 0..=7 are dots 1..=8.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Cell(pub u8);

impl Cell {
    /// The blank cell (no dots).
    pub const BLANK: Cell = Cell(0);

    /// A cell from an ISO dot mask.
    #[must_use]
    pub const fn new(mask: u8) -> Cell {
        Cell(mask)
    }

    /// The ISO dot mask.
    #[must_use]
    pub const fn mask(self) -> u8 {
        self.0
    }

    /// True when no dot is set.
    #[must_use]
    pub const fn is_blank(self) -> bool {
        self.0 == 0
    }

    /// True when all bits of `dots` are set.
    #[must_use]
    pub const fn has(self, dots: u8) -> bool {
        self.0 & dots == dots
    }

    /// OR `dots` into the cell.
    #[must_use]
    pub const fn with_dots(self, dots: u8) -> Cell {
        Cell(self.0 | dots)
    }

    /// Restrict the cell to six dots (`DOTS_6_MASK`).
    #[must_use]
    pub const fn masked6(self) -> Cell {
        Cell(self.0 & DOTS_6_MASK)
    }

    /// The Unicode braille pattern character (`U+2800 + mask`).
    #[must_use]
    pub const fn to_char(self) -> char {
        match char::from_u32(0x2800 + self.0 as u32) {
            Some(c) => c,
            // 0x2800..=0x28FF is always a scalar value; the fallback is unreachable.
            None => '\u{2800}',
        }
    }

    /// Parse a Unicode braille pattern character (`U+2800..=U+28FF`).
    #[must_use]
    pub const fn from_char(c: char) -> Option<Cell> {
        let code = c as u32;
        if code >= 0x2800 && code <= 0x28FF {
            Some(Cell((code - 0x2800) as u8))
        } else {
            None
        }
    }

    /// Convert one liblouis `dotsIO` output word.
    ///
    /// Returns `None` when `LOU_DOTS` is absent (a table error for that output cell) and
    /// whether bits for dots 9..=15 were set and truncated (ADR-0009 section 5.2).
    #[must_use]
    pub const fn from_lou_dots(word: u32) -> Option<(Cell, bool)> {
        if word & LOU_DOTS == 0 {
            return None;
        }
        let overflow = word & 0x7F00 != 0;
        Some((Cell((word & 0xFF) as u8), overflow))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_and_dot_constants() {
        assert!(Cell::BLANK.is_blank());
        assert_eq!(Cell::BLANK.mask(), 0);
        assert_eq!(DOT1 | DOT2 | DOT3 | DOT4 | DOT5 | DOT6, DOTS_6_MASK);
        assert_eq!(DOTS_6_MASK | DOT7 | DOT8, DOTS_8_MASK);
        assert!(Cell(0x41).has(DOT1));
        assert!(Cell(0x41).has(DOT7));
        assert!(!Cell(0x41).has(DOT8));
    }

    #[test]
    fn masks_and_overlays() {
        assert_eq!(Cell(0x49).masked6(), Cell(0x09));
        assert_eq!(Cell(0x01).with_dots(DOT7 | DOT8), Cell(0xC1));
        assert_eq!(Cell(0x28).with_dots(0xC0), Cell(0xE8));
    }

    #[test]
    fn unicode_round_trip() {
        for mask in 0..=u8::MAX {
            let cell = Cell(mask);
            let c = cell.to_char();
            assert_eq!(Cell::from_char(c), Some(cell));
            assert_eq!(c as u32, 0x2800 + u32::from(mask));
        }
        assert_eq!(Cell::from_char('a'), None);
        assert_eq!(Cell::from_char('\u{27FF}'), None);
        assert_eq!(Cell::from_char('\u{2900}'), None);
    }

    #[test]
    fn liblouis_dots_conversion() {
        assert_eq!(
            Cell::from_lou_dots(0x8000 | 0x4F),
            Some((Cell(0x4F), false))
        );
        assert_eq!(Cell::from_lou_dots(0x0F), None);
        // Dot 9+ bits are truncated and reported.
        assert_eq!(
            Cell::from_lou_dots(0x8000 | 0x0101),
            Some((Cell(0x01), true))
        );
        assert_eq!(Cell::from_lou_dots(0xFFFF), Some((Cell(0xFF), true)));
    }
}
