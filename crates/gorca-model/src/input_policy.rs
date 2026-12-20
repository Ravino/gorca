// SPDX-License-Identifier: GPL-3.0-or-later
//! The per-node input policy an add-on declares (ADR-0032 section 2.1).
//!
//! A policy says something about **keys**, never about what a node is: it is not a `Group`, not
//! a `SemFlags` bit and invisible to selectors and plugins (IP-I2). It lives in the document
//! mirror beside the fused entry (`gorca_doc::web::NodeData::policy`), written only by the
//! document actor and gone with its source.
//!
//! The types are plain data: the resolution rules (nearest declaration, owner precedence) live
//! in the writer (`gorca-core`), the decisions that read a policy in the Reader.

use std::sync::Arc;

/// What an add-on says about the items inside a container (ADR-0032 IF-3).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ItemFocus {
    /// No rule: the default (NVDA's rule, a focused collection item enters focus mode).
    #[default]
    Inherit,
    /// Stay in browse mode when focus lands on an item of the container.
    Browse,
    /// Keep today's rule explicitly (it beats `Browse` of another add-on, IF-4, and ends the
    /// walk at a nested container, IF-3).
    Core,
}

/// A chord list an add-on asked the reader not to grab while it is active (PK-1).
///
/// The chords are normalised chord text (`alt+shift+up`); the Reader parses them against the
/// effective keymap and drops the ones PK-2 forbids.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct PassSet {
    /// Display name of the owning add-on (learn mode says it; never an identifier).
    pub owner: Arc<str>,
    /// The manifest `[[pass-keys]]` id of the set (1..=8).
    pub id: u8,
    /// Normalised chord text, 1..=16 entries.
    pub chords: Arc<[Arc<str>]>,
}

/// The resolved policy of one node (owner precedence already applied).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NodePolicy {
    /// The item-focus rule.
    pub items: ItemFocus,
    /// The pass-key set attached to the node, if any.
    pub pass: Option<Arc<PassSet>>,
}

impl NodePolicy {
    /// True when the policy says nothing (the writer never publishes such a value).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items == ItemFocus::Inherit && self.pass.is_none()
    }
}
