// SPDX-License-Identifier: GPL-3.0-or-later
//! What an add-on or the document actor knows about a list's extent (ADR-0030 RL-2..RL-4).
//!
//! A list's extent is not a semantic group: it is a structural side table of the fused model,
//! beside the input policy, written by the document actor only and gone with its source. A
//! plugin may say one thing — that the list is open-ended (RL-2); never a number (LP-1). The
//! actor marks a list suspected after a scroll-attributed churn episode (RL-3).

use std::sync::Arc;

/// The plugin that declared a list open-ended (RL-2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtentOwner {
    /// Display name of the owning add-on (names the source in `explain`).
    pub owner: Arc<str>,
    /// A T3-trusted declaration is built but tainted (ADR-0029 trust table); T2 is not.
    pub tainted: bool,
}

/// The resolved extent claim of one list node.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NodeExtent {
    /// A plugin declared the list open-ended (RL-2), if any.
    pub open_ended: Option<ExtentOwner>,
    /// RL-3: a scroll-attributed churn episode was observed for this list in this document.
    pub suspect: bool,
}

impl NodeExtent {
    /// True when the claim says nothing (never published).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.open_ended.is_none() && !self.suspect
    }
}
