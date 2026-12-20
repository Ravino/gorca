// SPDX-License-Identifier: GPL-3.0-or-later
//! Indentation measurement shared by every line presentation (ADR-0017 CU-6).
//!
//! Leading spaces count one column each and a leading tab `text.tab_width` columns; blank lines
//! are ignored by the caller. The result is deliberately small and allocation-free so the line
//! path can measure before deciding whether anything changed.

/// The leading whitespace of one line.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Indent {
    /// Visual columns: spaces plus `tabs * tab_width` (a tab is at least one column).
    pub columns: u32,
    /// Leading U+0020 spaces.
    pub spaces: u32,
    /// Leading U+0009 tabs.
    pub tabs: u32,
    /// The line holds no non-whitespace characters.
    pub blank: bool,
}

/// Measure the indentation of `line`. `tab_width` is clamped to at least 1.
pub fn measure(line: &str, tab_width: u8) -> Indent {
    let width = u32::from(tab_width.max(1));
    let mut spaces = 0u32;
    let mut tabs = 0u32;
    for c in line.chars() {
        match c {
            ' ' => spaces = spaces.saturating_add(1),
            '\t' => tabs = tabs.saturating_add(1),
            _ => break,
        }
    }
    let columns = spaces.saturating_add(tabs.saturating_mul(width));
    let blank = line.trim().is_empty();
    Indent {
        columns,
        spaces,
        tabs,
        blank,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_spaces_and_tabs_count_in_columns() {
        assert_eq!(
            measure("    hello", 8),
            Indent {
                columns: 4,
                spaces: 4,
                tabs: 0,
                blank: false
            }
        );
        assert_eq!(
            measure("\t\x20hello", 8),
            Indent {
                columns: 9,
                spaces: 1,
                tabs: 1,
                blank: false
            }
        );
        assert_eq!(
            measure("\t  x", 4),
            Indent {
                columns: 6,
                spaces: 2,
                tabs: 1,
                blank: false
            }
        );
        // A tab width of zero is treated as one column.
        assert_eq!(measure("\t\tx", 0).columns, 2);
    }

    #[test]
    fn leading_whitespace_other_than_space_and_tab_does_not_count() {
        let m = measure("\u{00a0}  x", 8);
        assert_eq!((m.columns, m.spaces, m.tabs), (0, 0, 0));
        assert!(!m.blank);
    }

    #[test]
    fn blank_lines_are_flagged_and_whitespace_does_not_overflow() {
        for line in ["", "   ", "\t \t\r\n"] {
            let m = measure(line, 8);
            assert!(m.blank, "{line:?}");
        }
        assert!(!measure("x", 8).blank);
        assert_eq!(measure(&" ".repeat(5000), 8).columns, 5000);
    }
}
