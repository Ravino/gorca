// SPDX-License-Identifier: GPL-3.0-or-later
//! Real recorded AT-SPI nodes with `aria-details` (the browser `aria-props` fixtures) reach the
//! normaliser as `HAS_DETAILS`, without inventing a `NodeKey` target: the target relation is not
//! read by this source, so `sem.text.details_target` stays `None` and the core answers the
//! `HAS_DETAILS` case from the flag rather than from test-only data.

mod common;

use common::{find, load, run};
use gorca_model::sem::SemFlags;

#[test]
fn recorded_aria_details_nodes_set_has_details_without_a_fabricated_target() {
    for engine in ["firefox", "chromium"] {
        let recs = load(engine, "aria-props").expect("aria-props fixture");
        for fixture in ["p-details", "rel-details-src"] {
            let rec = find(&recs, engine, fixture).unwrap_or_else(|| panic!("{engine} {fixture}"));
            let r = run(engine, rec);
            assert!(
                r.sem.flags.contains(SemFlags::HAS_DETAILS),
                "{engine} {fixture}: details attrs lost"
            );
            let target = r
                .sem
                .text
                .as_deref()
                .and_then(|t| t.details_target)
                .is_some();
            assert!(
                !target,
                "{engine} {fixture}: no source relation target is mapped here"
            );
        }
        for fixture in ["p-details-target", "rel-details-dst"] {
            let rec = find(&recs, engine, fixture).unwrap_or_else(|| panic!("{engine} {fixture}"));
            let r = run(engine, rec);
            assert!(
                !r.sem.flags.contains(SemFlags::HAS_DETAILS),
                "{engine} {fixture}: the details target itself has no details"
            );
            let target = r
                .sem
                .text
                .as_deref()
                .and_then(|t| t.details_target)
                .is_some();
            assert!(!target, "{engine} {fixture}: unexpected details target");
        }
    }
}
