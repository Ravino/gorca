// SPDX-License-Identifier: GPL-3.0-or-later
//! Fact sources (M22a-C4, ADR-0024 section 2.2): the daemon registers every source the process
//! runs, so `debug.explain_last` can name what produced a fused value.
//!
//! Today that is the AT-SPI connector, a Primary source of trust tier T1 at `SourceId{0,0}`
//! (slot 0, generation 0: the registry's first slot is never recycled), plus the optional
//! AccessKit connector at `SourceId{1,0}` when `sources.accesskit = true` (ADR-0014 section
//! 7.2). Non-primary sources register through the core's shared `FactEngine` directory at
//! runtime; the core never imports a connector's types, it only sees names and ids.

use gorca_core::{Core, SourceDirectory};

/// The sources of this process. Disabled AccessKit leaves no entry.
pub(crate) fn sources(accesskit: bool) -> SourceDirectory {
    SourceDirectory::with_sources(accesskit)
}

/// Hand the registered sources to the core.
pub(crate) fn wire_sources(core: Core, accesskit: bool) -> Core {
    core.with_sources(sources(accesskit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gorca_core::{ACCESSKIT_SOURCE, ATSPI_SOURCE};
    use gorca_model::sem::{SourceClass, TrustTier};

    #[test]
    fn atspi_is_the_primary_at_slot_zero() {
        let d = sources(false);
        let a = d.get(ATSPI_SOURCE);
        assert_eq!(a.as_ref().map(|s| s.name.as_ref()), Some("atspi"));
        assert_eq!(
            a.as_ref().map(|s| (s.class, s.tier)),
            Some((SourceClass::Primary, TrustTier::T1Platform))
        );
        assert_eq!((ATSPI_SOURCE.slot, ATSPI_SOURCE.generation), (0, 0));
        assert_eq!(d.len(), 1);
        assert!(d.get(ACCESSKIT_SOURCE).is_none());
    }

    #[test]
    fn accesskit_is_registered_only_when_enabled() {
        let d = sources(true);
        let ak = d.get(ACCESSKIT_SOURCE);
        assert_eq!(ak.as_ref().map(|s| s.name.as_ref()), Some("accesskit"));
        assert_eq!(
            ak.as_ref().map(|s| (s.class, s.tier)),
            Some((SourceClass::Primary, TrustTier::T1Platform))
        );
        assert_eq!((ACCESSKIT_SOURCE.slot, ACCESSKIT_SOURCE.generation), (1, 0));
        assert_eq!(d.len(), 2);
    }
}
