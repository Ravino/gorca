// SPDX-License-Identifier: GPL-3.0-or-later
//! Canonical braille key names and control commands (ADR-0009 sections 8.6 and 10).

use std::fmt;
use std::str::FromStr;

/// A canonical braille display key (chord spelling `brl+<name>` in the keymap).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum BrailleKey {
    /// Page pan left (FWINLT).
    PanLeft,
    /// Page pan right (FWINRT).
    PanRight,
    /// Half-page pan left (HWINLT).
    PanLeftHalf,
    /// Half-page pan right (HWINRT).
    PanRightHalf,
    /// One-cell pan left (CHRLT).
    CellLeft,
    /// One-cell pan right (CHRRT).
    CellRight,
    /// Line up (LNUP).
    LineUp,
    /// Line down (LNDN).
    LineDown,
    /// Top (TOP).
    Top,
    /// Bottom (BOT).
    Bottom,
    /// Line start (LNBEG).
    LineStart,
    /// Line end (LNEND).
    LineEnd,
    /// Page/window up (WINUP).
    WinUp,
    /// Page/window down (WINDN).
    WinDown,
    /// Home (HOME).
    Home,
    /// Back (BACK).
    Back,
    /// Refresh (REFRESH).
    Refresh,
    /// Function key 1.
    Fn1,
    /// Function key 2.
    Fn2,
    /// Function key 3.
    Fn3,
    /// Function key 4.
    Fn4,
    /// Function key 5.
    Fn5,
    /// Function key 6.
    Fn6,
    /// Function key 7.
    Fn7,
    /// Function key 8.
    Fn8,
    /// Function key 9.
    Fn9,
    /// Function key 10.
    Fn10,
    /// Function key 11.
    Fn11,
    /// Function key 12.
    Fn12,
    /// Preferences menu (PREFMENU, extended).
    PrefMenu,
    /// Info (INFO, extended).
    Info,
    /// Help (HELP, extended).
    Help,
}

impl BrailleKey {
    /// Every canonical key, in a stable order.
    pub const ALL: [BrailleKey; 32] = [
        BrailleKey::PanLeft,
        BrailleKey::PanRight,
        BrailleKey::PanLeftHalf,
        BrailleKey::PanRightHalf,
        BrailleKey::CellLeft,
        BrailleKey::CellRight,
        BrailleKey::LineUp,
        BrailleKey::LineDown,
        BrailleKey::Top,
        BrailleKey::Bottom,
        BrailleKey::LineStart,
        BrailleKey::LineEnd,
        BrailleKey::WinUp,
        BrailleKey::WinDown,
        BrailleKey::Home,
        BrailleKey::Back,
        BrailleKey::Refresh,
        BrailleKey::Fn1,
        BrailleKey::Fn2,
        BrailleKey::Fn3,
        BrailleKey::Fn4,
        BrailleKey::Fn5,
        BrailleKey::Fn6,
        BrailleKey::Fn7,
        BrailleKey::Fn8,
        BrailleKey::Fn9,
        BrailleKey::Fn10,
        BrailleKey::Fn11,
        BrailleKey::Fn12,
        BrailleKey::PrefMenu,
        BrailleKey::Info,
        BrailleKey::Help,
    ];

    /// The canonical name used in `brl+<name>` chords and the helper protocol.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            BrailleKey::PanLeft => "pan_left",
            BrailleKey::PanRight => "pan_right",
            BrailleKey::PanLeftHalf => "pan_left_half",
            BrailleKey::PanRightHalf => "pan_right_half",
            BrailleKey::CellLeft => "cell_left",
            BrailleKey::CellRight => "cell_right",
            BrailleKey::LineUp => "line_up",
            BrailleKey::LineDown => "line_down",
            BrailleKey::Top => "top",
            BrailleKey::Bottom => "bottom",
            BrailleKey::LineStart => "line_start",
            BrailleKey::LineEnd => "line_end",
            BrailleKey::WinUp => "win_up",
            BrailleKey::WinDown => "win_down",
            BrailleKey::Home => "home",
            BrailleKey::Back => "back",
            BrailleKey::Refresh => "refresh",
            BrailleKey::Fn1 => "fn1",
            BrailleKey::Fn2 => "fn2",
            BrailleKey::Fn3 => "fn3",
            BrailleKey::Fn4 => "fn4",
            BrailleKey::Fn5 => "fn5",
            BrailleKey::Fn6 => "fn6",
            BrailleKey::Fn7 => "fn7",
            BrailleKey::Fn8 => "fn8",
            BrailleKey::Fn9 => "fn9",
            BrailleKey::Fn10 => "fn10",
            BrailleKey::Fn11 => "fn11",
            BrailleKey::Fn12 => "fn12",
            BrailleKey::PrefMenu => "pref_menu",
            BrailleKey::Info => "info",
            BrailleKey::Help => "help",
        }
    }

    /// True for keys in the basic accepted set (accepted even with `extended_keys = false`).
    #[must_use]
    pub const fn is_basic(self) -> bool {
        !matches!(
            self,
            BrailleKey::Fn1
                | BrailleKey::Fn2
                | BrailleKey::Fn3
                | BrailleKey::Fn4
                | BrailleKey::Fn5
                | BrailleKey::Fn6
                | BrailleKey::Fn7
                | BrailleKey::Fn8
                | BrailleKey::Fn9
                | BrailleKey::Fn10
                | BrailleKey::Fn11
                | BrailleKey::Fn12
                | BrailleKey::PrefMenu
                | BrailleKey::Info
                | BrailleKey::Help
        )
    }

    /// The function number for `fn1..=fn12`.
    #[must_use]
    pub const fn fn_number(self) -> Option<u8> {
        match self {
            BrailleKey::Fn1 => Some(1),
            BrailleKey::Fn2 => Some(2),
            BrailleKey::Fn3 => Some(3),
            BrailleKey::Fn4 => Some(4),
            BrailleKey::Fn5 => Some(5),
            BrailleKey::Fn6 => Some(6),
            BrailleKey::Fn7 => Some(7),
            BrailleKey::Fn8 => Some(8),
            BrailleKey::Fn9 => Some(9),
            BrailleKey::Fn10 => Some(10),
            BrailleKey::Fn11 => Some(11),
            BrailleKey::Fn12 => Some(12),
            BrailleKey::PanLeft
            | BrailleKey::PanRight
            | BrailleKey::PanLeftHalf
            | BrailleKey::PanRightHalf
            | BrailleKey::CellLeft
            | BrailleKey::CellRight
            | BrailleKey::LineUp
            | BrailleKey::LineDown
            | BrailleKey::Top
            | BrailleKey::Bottom
            | BrailleKey::LineStart
            | BrailleKey::LineEnd
            | BrailleKey::WinUp
            | BrailleKey::WinDown
            | BrailleKey::Home
            | BrailleKey::Back
            | BrailleKey::Refresh
            | BrailleKey::PrefMenu
            | BrailleKey::Info
            | BrailleKey::Help => None,
        }
    }

    /// The `brl+<name>` chord spelling.
    #[must_use]
    pub fn chord(self) -> String {
        let mut s = String::with_capacity(4 + self.as_str().len());
        s.push_str("brl+");
        s.push_str(self.as_str());
        s
    }
}

impl fmt::Display for BrailleKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BrailleKey {
    type Err = KeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse(s)
    }
}

/// Parse a canonical braille key name (no `brl+` prefix).
pub fn parse(s: &str) -> Result<BrailleKey, KeyError> {
    let key = match s {
        "pan_left" => BrailleKey::PanLeft,
        "pan_right" => BrailleKey::PanRight,
        "pan_left_half" => BrailleKey::PanLeftHalf,
        "pan_right_half" => BrailleKey::PanRightHalf,
        "cell_left" => BrailleKey::CellLeft,
        "cell_right" => BrailleKey::CellRight,
        "line_up" => BrailleKey::LineUp,
        "line_down" => BrailleKey::LineDown,
        "top" => BrailleKey::Top,
        "bottom" => BrailleKey::Bottom,
        "line_start" => BrailleKey::LineStart,
        "line_end" => BrailleKey::LineEnd,
        "win_up" => BrailleKey::WinUp,
        "win_down" => BrailleKey::WinDown,
        "home" => BrailleKey::Home,
        "back" => BrailleKey::Back,
        "refresh" => BrailleKey::Refresh,
        "fn1" => BrailleKey::Fn1,
        "fn2" => BrailleKey::Fn2,
        "fn3" => BrailleKey::Fn3,
        "fn4" => BrailleKey::Fn4,
        "fn5" => BrailleKey::Fn5,
        "fn6" => BrailleKey::Fn6,
        "fn7" => BrailleKey::Fn7,
        "fn8" => BrailleKey::Fn8,
        "fn9" => BrailleKey::Fn9,
        "fn10" => BrailleKey::Fn10,
        "fn11" => BrailleKey::Fn11,
        "fn12" => BrailleKey::Fn12,
        "pref_menu" => BrailleKey::PrefMenu,
        "info" => BrailleKey::Info,
        "help" => BrailleKey::Help,
        _ => return Err(KeyError { name: s.to_owned() }),
    };
    Ok(key)
}

/// An unknown braille key name.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("unknown braille key {name:?}")]
pub struct KeyError {
    /// The rejected name.
    pub name: String,
}

/// Pan direction.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PanDir {
    /// Toward earlier content.
    Left,
    /// Toward later content.
    Right,
}

/// Pan step size.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PanStep {
    /// One full page (content columns times rows).
    Page,
    /// Half a page, at least one cell.
    Half,
    /// One cell.
    Cell,
}

impl PanStep {
    /// Converts to an [`BrailleKey`] pan key for a direction and step.
    #[must_use]
    pub const fn key(self, dir: PanDir) -> BrailleKey {
        match (dir, self) {
            (PanDir::Left, PanStep::Page) => BrailleKey::PanLeft,
            (PanDir::Right, PanStep::Page) => BrailleKey::PanRight,
            (PanDir::Left, PanStep::Half) => BrailleKey::PanLeftHalf,
            (PanDir::Right, PanStep::Half) => BrailleKey::PanRightHalf,
            (PanDir::Left, PanStep::Cell) => BrailleKey::CellLeft,
            (PanDir::Right, PanStep::Cell) => BrailleKey::CellRight,
        }
    }
}

/// A pure braille control action (pan or refresh); never advances the epoch.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BrailleControl {
    /// Pan the displayed window.
    Pan {
        /// Direction.
        dir: PanDir,
        /// Step size.
        step: PanStep,
    },
    /// Force redraw / reconnect attempt.
    Refresh,
}

impl BrailleControl {
    /// The canonical display key that triggers this control, if any.
    #[must_use]
    pub const fn key(self) -> Option<BrailleKey> {
        match self {
            BrailleControl::Pan { dir, step } => Some(step.key(dir)),
            BrailleControl::Refresh => Some(BrailleKey::Refresh),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_keys_round_trip() {
        let mut names = std::collections::BTreeSet::new();
        for key in BrailleKey::ALL {
            let name = key.as_str();
            assert!(names.insert(name), "duplicate name {name}");
            assert_eq!(parse(name), Ok(key));
            assert_eq!(name.parse::<BrailleKey>(), Ok(key));
            assert!(
                name.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            );
            assert_eq!(key.chord(), format!("brl+{name}"));
            assert_eq!(key.to_string(), name);
        }
        assert_eq!(names.len(), 32);
    }

    #[test]
    fn basic_and_function_classification() {
        for key in BrailleKey::ALL {
            if let Some(n) = key.fn_number() {
                assert!(!key.is_basic());
                assert_eq!(key.as_str(), format!("fn{n}"));
            }
        }
        assert!(BrailleKey::PanLeft.is_basic());
        assert!(BrailleKey::Refresh.is_basic());
        assert!(!BrailleKey::PrefMenu.is_basic());
        assert!(!BrailleKey::Info.is_basic());
        assert!(!BrailleKey::Help.is_basic());
        assert_eq!(BrailleKey::Fn12.fn_number(), Some(12));
        assert_eq!(BrailleKey::PanLeft.fn_number(), None);
    }

    #[test]
    fn unknown_and_chord_prefix_rejected() {
        assert!(parse("bogus").is_err());
        assert!(parse("brl+pan_left").is_err());
        assert!(parse("PAN_LEFT").is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn pan_keys_and_controls() {
        assert_eq!(
            BrailleControl::Pan {
                dir: PanDir::Left,
                step: PanStep::Half
            }
            .key(),
            Some(BrailleKey::PanLeftHalf)
        );
        assert_eq!(
            BrailleControl::Pan {
                dir: PanDir::Right,
                step: PanStep::Cell
            }
            .key(),
            Some(BrailleKey::CellRight)
        );
        assert_eq!(BrailleControl::Refresh.key(), Some(BrailleKey::Refresh));
        assert_eq!(PanStep::Page.key(PanDir::Right), BrailleKey::PanRight);
    }
}
