// SPDX-License-Identifier: GPL-3.0-or-later
//! Extension chooser source port (ADR-0034 §2.9).
//!
//! The core knows only [`super::source::ChooserSource`]; this module defines the internal raw
//! page request and reply shapes the extension host adapter sends to an extension actor. The
//! actor never runs on the Reader: a request is addressed by extension, source and category,
//! carries its generation and interactive deadline, and the answer is delivered through the
//! [`ChooserOut`] listener as a normal `ReaderMsg::ChooserPage`.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use super::types::FoldedFilter;

/// One page request to an extension actor (ADR-0034 §2.9):
/// `{ ext, source, category, range, filter, generation, deadline }`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtPageRequest {
    pub ext: Arc<str>,
    pub source: Arc<str>,
    pub category: u32,
    pub range: Range<u32>,
    pub filter: FoldedFilter,
    pub generation: u32,
    pub deadline: Duration,
}

/// Actions an extension item may carry; all are data, executed by the core executor.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ExtItemAction {
    Move,
    Activate,
    CopyText,
    RunCommand,
    ActivateSecondary,
    ExtEffect(u16),
    None,
}

/// Item state of a raw extension item (a bit-like mirror of `StateSet`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ExtItemState {
    pub visited: bool,
    pub checked: bool,
    pub expanded: bool,
    pub selected: bool,
    pub current: bool,
    pub secret_stripped: bool,
}

/// One raw item an extension returns (plain text; validated by the host adapter).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtItem {
    pub label: String,
    pub detail: Option<String>,
    pub lang: Option<String>,
    pub key: u64,
    pub level: Option<u8>,
    pub state: ExtItemState,
    pub actions: Vec<ExtItemAction>,
}

/// One raw page an extension returns.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExtPage {
    pub items: Vec<ExtItem>,
    pub total: Option<usize>,
    pub more: bool,
}

/// Reply of an extension actor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExtPageReply {
    Page(ExtPage),
    /// The extension faulted, is disabled or reported an error.
    Unavailable(String),
}

/// Completion callback of one request. The actor calls it once; the host adapter enforces the
/// deadline and ignores later calls.
pub type ExtReplySink = Box<dyn FnOnce(ExtPageReply) + Send>;

/// One action request for an extension source (after the chooser mode closed).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtActRequest {
    pub ext: Arc<str>,
    pub source: Arc<str>,
    pub key: u64,
    pub secondary: bool,
}

/// Where the host sends a page request (an extension actor's bounded queue or a fake host in
/// tests). It must never block: the call returns and the reply comes later through `reply`.
pub trait ExtChooserPort: Send + Sync {
    fn request(&self, req: ExtPageRequest, reply: ExtReplySink);
    /// Item action; extension effects arrive through [`crate::ExtSink`]. `Err` reports a
    /// dropped action (no live slot, queue full or disconnected) to the caller for diagnostics.
    fn act(&self, _req: ExtActRequest) -> Result<(), &'static str> {
        Ok(())
    }
}
