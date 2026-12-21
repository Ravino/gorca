// SPDX-License-Identifier: GPL-3.0-or-later
//! The `accesskit` semantic source-profile bundle (ADR-0014 section 3.2, 6.2, 6.6).
//!
//! The tables are text embedded in the crate and parsed/validated by `gorca-fuse` in the
//! connector and in tests. AccessKit has no AT-SPI-specific quirk rows, its `PI` default is
//! `["p0"]`, and nothing is statically inexpressible.

use gorca_model::SemTables;

/// Profile name, for logs and `explain`.
pub const PROFILE_NAME: &str = "accesskit";

/// `[[rule]]` document for `QuirkSet::parse` (empty: no AccessKit quirks).
pub const QUIRKS: &str = include_str!("../profile/quirks.toml");

/// `[pi]` document for `parse_pi` (`default = ["p0"]`).
pub const PI: &str = include_str!("../profile/pi.toml");

/// `[[row]]` document for `parse_inexpressible` (empty).
pub const INEXPRESSIBLE: &str = include_str!("../profile/inexpressible.toml");

/// The `SemTables` bundle an AccessKit-owned app hands to the core inside `AppInfo`.
pub fn profile_tables() -> SemTables {
    SemTables {
        name: PROFILE_NAME,
        quirks: QUIRKS,
        pi: PI,
        inexpressible: INEXPRESSIBLE,
    }
}
