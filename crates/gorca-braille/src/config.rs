// SPDX-License-Identifier: GPL-3.0-or-later
//! Braille configuration shared by the core, the service and the helper (ADR-0009 section 9).

use std::fmt;
use std::str::FromStr;

use crate::present::LangTag;
use crate::tables::TableOverride;

/// Maximum logical display columns accepted by configuration (`braille.display_size`).
pub const MAX_DISPLAY_SIZE: u16 = 120;
/// Maximum hardware/display width the pure layout will allocate (hostile input bound).
pub const MAX_DISPLAY_COLS: u16 = 1024;
/// Maximum hardware/display rows the pure layout will allocate.
pub const MAX_DISPLAY_ROWS: u16 = 256;

/// `braille.computer_braille`: when to use a computer braille table.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ComputerBraille {
    /// Computer in terminals, editable text and code-like fields; literary elsewhere.
    #[default]
    Auto,
    /// Always computer (except the 6-dot fallback).
    Always,
    /// Never computer; literary everywhere.
    Never,
}

impl ComputerBraille {
    /// The configuration string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ComputerBraille::Auto => "auto",
            ComputerBraille::Always => "always",
            ComputerBraille::Never => "never",
        }
    }
}

impl fmt::Display for ComputerBraille {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ComputerBraille {
    type Err = ConfigEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "auto" => Ok(ComputerBraille::Auto),
            "always" => Ok(ComputerBraille::Always),
            "never" => Ok(ComputerBraille::Never),
            _ => Err(ConfigEnumError::new("computer_braille", s)),
        }
    }
}

/// `braille.dots`: effective cell dots policy.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum DotsPolicy {
    /// Take `DEVICE_CELL_SIZE` when Ready (6 or 8; anything else -> 8).
    #[default]
    Auto,
    /// Force six dots.
    Six,
    /// Force eight dots.
    Eight,
}

impl DotsPolicy {
    /// The configuration string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            DotsPolicy::Auto => "auto",
            DotsPolicy::Six => "6",
            DotsPolicy::Eight => "8",
        }
    }
}

impl fmt::Display for DotsPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DotsPolicy {
    type Err = ConfigEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "auto" => Ok(DotsPolicy::Auto),
            "6" => Ok(DotsPolicy::Six),
            "8" => Ok(DotsPolicy::Eight),
            _ => Err(ConfigEnumError::new("dots", s)),
        }
    }
}

/// Effective cell dots after resolving [`DotsPolicy`] against the display.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum EffectiveDots {
    /// Six-dot cells: mask cells with `0x3F`, no dot 7/8 overlays or selection masks.
    Six,
    /// Eight-dot cells.
    #[default]
    Eight,
}

impl EffectiveDots {
    /// Resolve a policy against the display's reported `DEVICE_CELL_SIZE`.
    ///
    /// `auto` takes 6 only when the device reports exactly 6; 6 or 8 force the value; any other
    /// reported value resolves to 8 (the helper counts the diagnostic).
    #[must_use]
    pub const fn resolve(policy: DotsPolicy, device_cell_dots: u8) -> EffectiveDots {
        match policy {
            DotsPolicy::Auto => {
                if device_cell_dots == 6 {
                    EffectiveDots::Six
                } else {
                    EffectiveDots::Eight
                }
            }
            DotsPolicy::Six => EffectiveDots::Six,
            DotsPolicy::Eight => EffectiveDots::Eight,
        }
    }

    /// True for an effective 6-dot display.
    #[must_use]
    pub const fn is_six(self) -> bool {
        matches!(self, EffectiveDots::Six)
    }

    /// The reported cell size (6 or 8) for display info.
    #[must_use]
    pub const fn cell_dots(self) -> u8 {
        match self {
            EffectiveDots::Six => 6,
            EffectiveDots::Eight => 8,
        }
    }
}

/// `braille.cursor`: cursor indicator style.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum CursorStyle {
    /// OR dots 7 and 8 on the cursor cell; falls back to `blink` on 6-dot.
    #[default]
    Dots78,
    /// OR dot 7; falls back to `blink` on 6-dot.
    Dot7,
    /// OR dot 8; falls back to `blink` on 6-dot.
    Dot8,
    /// BrlAPI server cursor, no overlay.
    Blink,
    /// No cursor.
    Off,
}

impl CursorStyle {
    /// The configuration string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CursorStyle::Dots78 => "dots78",
            CursorStyle::Dot7 => "dot7",
            CursorStyle::Dot8 => "dot8",
            CursorStyle::Blink => "blink",
            CursorStyle::Off => "off",
        }
    }

    /// The overlay mask on an effective 8-dot display, if this style uses overlays.
    #[must_use]
    pub const fn overlay_mask(self) -> Option<u8> {
        match self {
            CursorStyle::Dots78 => Some(crate::cell::DOT7 | crate::cell::DOT8),
            CursorStyle::Dot7 => Some(crate::cell::DOT7),
            CursorStyle::Dot8 => Some(crate::cell::DOT8),
            CursorStyle::Blink | CursorStyle::Off => None,
        }
    }
}

impl fmt::Display for CursorStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CursorStyle {
    type Err = ConfigEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "dots78" => Ok(CursorStyle::Dots78),
            "dot7" => Ok(CursorStyle::Dot7),
            "dot8" => Ok(CursorStyle::Dot8),
            "blink" => Ok(CursorStyle::Blink),
            "off" => Ok(CursorStyle::Off),
            _ => Err(ConfigEnumError::new("cursor", s)),
        }
    }
}

/// `braille.status_cells`: gorca-rendered status columns reserved from content width.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum StatusCells {
    /// No reserved columns.
    #[default]
    Off,
    /// One left column: the mode letter.
    Left,
    /// One right column: the priority flag.
    Right,
    /// Two columns: mode letter on the left, flag on the right.
    Both,
}

impl StatusCells {
    /// The configuration string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            StatusCells::Off => "off",
            StatusCells::Left => "left",
            StatusCells::Right => "right",
            StatusCells::Both => "both",
        }
    }

    /// Reserved columns (0, 1, 1 or 2).
    #[must_use]
    pub const fn cols(self) -> u16 {
        match self {
            StatusCells::Off => 0,
            StatusCells::Left | StatusCells::Right => 1,
            StatusCells::Both => 2,
        }
    }

    /// Whether a left (mode) status column is present.
    #[must_use]
    pub const fn has_left(self) -> bool {
        matches!(self, StatusCells::Left | StatusCells::Both)
    }

    /// Whether a right (flag) status column is present.
    #[must_use]
    pub const fn has_right(self) -> bool {
        matches!(self, StatusCells::Right | StatusCells::Both)
    }
}

impl fmt::Display for StatusCells {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StatusCells {
    type Err = ConfigEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "off" => Ok(StatusCells::Off),
            "left" => Ok(StatusCells::Left),
            "right" => Ok(StatusCells::Right),
            "both" => Ok(StatusCells::Both),
            _ => Err(ConfigEnumError::new("status_cells", s)),
        }
    }
}

/// `braille.verbosity`: role/state word verbosity.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum BrailleVerbosity {
    /// Use catalog abbreviations (`br-*`) for role and state words when present.
    #[default]
    Brief,
    /// Use the same words as speech.
    Full,
}

impl BrailleVerbosity {
    /// The configuration string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            BrailleVerbosity::Brief => "brief",
            BrailleVerbosity::Full => "full",
        }
    }
}

impl fmt::Display for BrailleVerbosity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BrailleVerbosity {
    type Err = ConfigEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "brief" => Ok(BrailleVerbosity::Brief),
            "full" => Ok(BrailleVerbosity::Full),
            _ => Err(ConfigEnumError::new("verbosity", s)),
        }
    }
}

/// A malformed configuration enum value.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid value {value:?} for braille.{field}")]
pub struct ConfigEnumError {
    /// Configuration key name (without the `braille.` prefix).
    pub field: &'static str,
    /// The rejected value.
    pub value: String,
}

impl ConfigEnumError {
    fn new(field: &'static str, value: &str) -> ConfigEnumError {
        ConfigEnumError {
            field,
            value: value.to_owned(),
        }
    }
}

/// The configuration sent to the braille service and helper (ADR-0009 section 9.1).
///
/// Reader-only settings (`focus`, `change`, `verbosity`, `report.braille`) are not part of the
/// helper configuration; `verbosity` lives in [`BrailleVerbosity`] for the core and tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrailleConfig {
    /// Master switch; false stops the helper and clears the display.
    pub enabled: bool,
    /// Logical columns; 0 = hardware columns; clamped to hardware columns.
    pub display_size: u16,
    /// Parsed `braille.table` override.
    pub table: TableOverride,
    /// When to use computer braille.
    pub computer_braille: ComputerBraille,
    /// Effective dots policy.
    pub dots: DotsPolicy,
    /// Cursor indicator style.
    pub cursor: CursorStyle,
    /// Reservable status columns.
    pub status_cells: StatusCells,
    /// Accept routing keys.
    pub routing_keys: bool,
    /// Accept function and extended keys.
    pub extended_keys: bool,
    /// UI language for catalog text and status/table fallback.
    pub ui_lang: LangTag,
}

impl Default for BrailleConfig {
    fn default() -> Self {
        BrailleConfig {
            enabled: true,
            display_size: 0,
            table: TableOverride::default(),
            computer_braille: ComputerBraille::Auto,
            dots: DotsPolicy::Auto,
            cursor: CursorStyle::Dots78,
            status_cells: StatusCells::Off,
            routing_keys: true,
            extended_keys: false,
            ui_lang: LangTag::default(),
        }
    }
}

impl BrailleConfig {
    /// Clamp configuration values into their accepted ranges.
    pub fn sanitize(&mut self) {
        if self.display_size > MAX_DISPLAY_SIZE {
            self.display_size = MAX_DISPLAY_SIZE;
        }
    }

    /// Effective cell dots for a device reporting `device_cell_dots`.
    #[must_use]
    pub const fn effective_dots(&self, device_cell_dots: u8) -> EffectiveDots {
        EffectiveDots::resolve(self.dots, device_cell_dots)
    }

    /// Build the table policy for a Ready display with the given cell size.
    #[must_use]
    pub fn table_policy(&self, device_cell_dots: u8) -> crate::tables::TablePolicy {
        crate::tables::TablePolicy::from_config(self, device_cell_dots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::TableOverride;

    #[test]
    fn defaults_match_adr() {
        let c = BrailleConfig::default();
        assert!(c.enabled);
        assert_eq!(c.display_size, 0);
        assert!(c.table.is_auto());
        assert_eq!(c.computer_braille, ComputerBraille::Auto);
        assert_eq!(c.dots, DotsPolicy::Auto);
        assert_eq!(c.cursor, CursorStyle::Dots78);
        assert_eq!(c.status_cells, StatusCells::Off);
        assert!(c.routing_keys);
        assert!(!c.extended_keys);
        assert_eq!(c.ui_lang.as_str(), "en");
    }

    #[test]
    fn enum_round_trips() {
        for v in [
            ComputerBraille::Auto,
            ComputerBraille::Always,
            ComputerBraille::Never,
        ] {
            assert_eq!(v.as_str().parse::<ComputerBraille>(), Ok(v));
        }
        for v in [DotsPolicy::Auto, DotsPolicy::Six, DotsPolicy::Eight] {
            assert_eq!(v.as_str().parse::<DotsPolicy>(), Ok(v));
        }
        for v in [
            CursorStyle::Dots78,
            CursorStyle::Dot7,
            CursorStyle::Dot8,
            CursorStyle::Blink,
            CursorStyle::Off,
        ] {
            assert_eq!(v.as_str().parse::<CursorStyle>(), Ok(v));
        }
        for v in [
            StatusCells::Off,
            StatusCells::Left,
            StatusCells::Right,
            StatusCells::Both,
        ] {
            assert_eq!(v.as_str().parse::<StatusCells>(), Ok(v));
        }
        for v in [BrailleVerbosity::Brief, BrailleVerbosity::Full] {
            assert_eq!(v.as_str().parse::<BrailleVerbosity>(), Ok(v));
        }
        assert!("bogus".parse::<CursorStyle>().is_err());
        assert_eq!(StatusCells::Both.cols(), 2);
        assert_eq!(StatusCells::Left.cols(), 1);
        assert_eq!(StatusCells::Off.cols(), 0);
    }

    #[test]
    fn effective_dots_resolution() {
        assert_eq!(
            EffectiveDots::resolve(DotsPolicy::Auto, 6),
            EffectiveDots::Six
        );
        assert_eq!(
            EffectiveDots::resolve(DotsPolicy::Auto, 8),
            EffectiveDots::Eight
        );
        assert_eq!(
            EffectiveDots::resolve(DotsPolicy::Auto, 0),
            EffectiveDots::Eight
        );
        assert_eq!(
            EffectiveDots::resolve(DotsPolicy::Auto, 7),
            EffectiveDots::Eight
        );
        assert_eq!(
            EffectiveDots::resolve(DotsPolicy::Six, 8),
            EffectiveDots::Six
        );
        assert_eq!(
            EffectiveDots::resolve(DotsPolicy::Eight, 6),
            EffectiveDots::Eight
        );
        assert!(EffectiveDots::Six.is_six());
        assert_eq!(EffectiveDots::Eight.cell_dots(), 8);
    }

    #[test]
    fn cursor_masks() {
        assert_eq!(CursorStyle::Dots78.overlay_mask(), Some(0xC0));
        assert_eq!(CursorStyle::Dot7.overlay_mask(), Some(0x40));
        assert_eq!(CursorStyle::Dot8.overlay_mask(), Some(0x80));
        assert_eq!(CursorStyle::Blink.overlay_mask(), None);
        assert_eq!(CursorStyle::Off.overlay_mask(), None);
    }

    #[test]
    fn sanitize_clamps_display_size() {
        let mut c = BrailleConfig {
            display_size: 999,
            table: TableOverride::default(),
            ..BrailleConfig::default()
        };
        c.sanitize();
        assert_eq!(c.display_size, MAX_DISPLAY_SIZE);
    }
}
