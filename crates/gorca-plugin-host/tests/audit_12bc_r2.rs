// SPDX-License-Identifier: GPL-3.0-or-later
//! Reviewer probes for the 12bc fix round (e3f92ed2): reserved entries removed from
//! `RESERVED_NAMES`, author checked by whole key only, and false positives of the word-run rule.
#![allow(clippy::pedantic, clippy::panic)]

use gorca_plugin_host::text::{Field, attribution_conflict};

/// Entries e3f92ed2 removed: a name or an author that is the system must still be refused.
#[test]
fn removed_reserved_entries_still_refuse() {
    let mut pass = Vec::new();
    for (f, t) in [
        (Field::Name, "Settings"),
        (Field::Name, "Help"),
        (Field::Name, "GNOME Shell"),
        (Field::Name, "Authentication Dialog"),
        (Field::Author, "GNOME Shell"),
        (Field::Author, "Authentication Dialog"),
        (Field::Author, "Settings"),
        (Field::Author, "Help"),
        (Field::Author, "System Alert"),
        (Field::Author, "Security Team"),
    ] {
        if attribution_conflict(f, t).is_none() {
            pass.push(format!("{f:?}={t}"));
        }
    }
    assert!(pass.is_empty(), "accepted: {pass:?}");
}

/// Information only: realistic plugin names the word-run rule refuses (prints, never fails).
#[test]
#[ignore = "audit 12bc r2: false-positive survey (informational)"]
fn false_positive_survey() {
    for n in [
        "Error Tracker",
        "Jira Login Helper",
        "Security Center",
        "Update Checker",
        "GNOME Look",
        "Shell Commands",
        "Root Cause Analyzer",
        "Privacy Notice Reader",
        "Sistema de Tickets",
        "Alert Manager",
        "Grafana Alerts",
        "Sentry Errors",
        "Sign In With Google",
        "Orca Bay Tickets",
        "Win10 Tools",
        "Area 51 Wiki",
        "Helpdesk",
    ] {
        println!(
            "{n:<24} {}",
            attribution_conflict(Field::Name, n).unwrap_or("ok")
        );
    }
}
