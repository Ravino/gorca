// SPDX-License-Identifier: GPL-3.0-or-later
//! Data types of the in-reader chooser (ADR-0034 §2.3, §2.8, §2.9).

use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gorca_i18n::MsgId;
use gorca_model::{DocId, DocNodeId, NodeKey};
use smallvec::SmallVec;

use crate::mode::ChooserId;

/// Call-size sanity limit of one page request (ADR-0034 §2.3).
pub const PAGE_ITEMS: usize = 64;
/// Fetch the adjacent page when the cursor is this close to a page edge.
pub const PREFETCH_MARGIN: usize = 8;
/// Above this many items in one category the filter key list is built off the Reader.
pub const COLD_FILTER_ITEMS: usize = 2000;
/// How often a background key build checks its generation counter.
pub const FILTER_CHECK_EVERY: usize = 256;
/// Interactive deadline of one extension page request (ADR-0034 §2.9).
pub const EXT_PAGE_DEADLINE: Duration = Duration::from_millis(250);
/// Largest page an extension may return; bigger is malformed, never truncated.
pub const MAX_EXT_PAGE_ITEMS: usize = 64;
/// Total text bytes accepted in one extension page (ADR-0034 §2.7 S-6).
pub const MAX_EXT_PAGE_BYTES: usize = 32 * 1024;
/// Longest rendered title of a chooser source or category (controls stripped, then cut).
pub const MAX_CHOOSER_TITLE_CHARS: usize = 256;

/// Title of a chooser source or category: a catalog message, plain text, or an extension
/// message reference in the extension's own namespace (resolved in the UI language at render).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChooserTitle {
    Catalog(MsgId),
    Text {
        text: Arc<str>,
        lang: Option<Arc<str>>,
    },
    /// A message reference from extension `ns`; resolved and sanitized by [`ChooserTitle::rendered`].
    ExtMsg {
        ns: Arc<str>,
        text: Arc<str>,
    },
}

/// Strip control characters, trim and cut to `max_chars`.
fn clean_title(text: &str, max_chars: usize) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    cleaned.trim().chars().take(max_chars).collect()
}

impl ChooserTitle {
    /// A plain-text title.
    pub fn text(text: impl Into<Arc<str>>, lang: Option<Arc<str>>) -> Self {
        Self::Text {
            text: text.into(),
            lang,
        }
    }

    /// The title in `lang`.
    pub fn rendered(&self, lang: gorca_i18n::Lang) -> Arc<str> {
        match self {
            ChooserTitle::Catalog(id) => Arc::from(gorca_i18n::t_in(lang, *id)),
            ChooserTitle::Text { text, .. } => Arc::clone(text),
            ChooserTitle::ExtMsg { ns, text } => {
                let resolved = gorca_i18n::ext::resolve_for(text, lang, ns);
                Arc::from(clean_title(&resolved, MAX_CHOOSER_TITLE_CHARS))
            }
        }
    }
}

/// Stable category identity within a source (never reused when categories change).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct CatId(pub u32);

/// One category offered by a source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Category {
    pub id: CatId,
    pub title: ChooserTitle,
}

impl Category {
    pub fn new(id: CatId, title: ChooserTitle) -> Self {
        Self { id, title }
    }
}

/// The identity an item's action validates against (ADR-0034 §2.3).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ItemKey {
    Node(NodeKey),
    Doc { doc: DocId, node: DocNodeId },
    Opaque(u64),
}

/// Item state shown through the existing `STATE` field (a bit-like mirror of `StateSet`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ItemState {
    pub visited: bool,
    pub checked: bool,
    pub expanded: bool,
    pub selected: bool,
    pub current: bool,
    /// The source held back secret text: only the non-secret label may be shown.
    pub secret_stripped: bool,
}

impl ItemState {
    /// True when no state word is set.
    pub fn is_empty(self) -> bool {
        !self.visited && !self.checked && !self.expanded && !self.selected && !self.current
    }
}

/// One row of a chooser page (ADR-0034 §2.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChooserItem {
    pub label: Arc<str>,
    /// URL, shortcut or role description (same fields as focus).
    pub detail: Option<Arc<str>>,
    pub lang: Option<Arc<str>>,
    pub key: ItemKey,
    /// Heading level, when the item is a heading.
    pub level: Option<u8>,
    pub state: ItemState,
}

impl ChooserItem {
    pub fn new(label: impl Into<Arc<str>>, key: ItemKey) -> Self {
        Self {
            label: label.into(),
            detail: None,
            lang: None,
            key,
            level: None,
            state: ItemState::default(),
        }
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<Arc<str>>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    #[must_use]
    pub fn with_lang(mut self, lang: impl Into<Arc<str>>) -> Self {
        self.lang = Some(lang.into());
        self
    }

    #[must_use]
    pub fn with_level(mut self, level: u8) -> Self {
        self.level = Some(level);
        self
    }

    #[must_use]
    pub fn with_state(mut self, state: ItemState) -> Self {
        self.state = state;
        self
    }
}

/// What an item does when activated (ADR-0034 §2.3). The action runs after the mode closes.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ChooserAction {
    Move,
    Activate,
    CopyText,
    RunCommand,
    ActivateSecondary,
    ExtEffect(u16),
    None,
}

/// High-byte tags of `ItemKey::Opaque` for the built-in sources, so the Reader can apply a
/// validated action to the right subsystem without adding a field to the frozen item shape.
pub const KEY_TAG_SHIFT: u32 = 56;
pub const TAG_COMMAND: u64 = 0;
pub const TAG_SPEECH_HISTORY: u64 = 1;
pub const TAG_FIND_HISTORY: u64 = 2;
pub const TAG_NOTIFICATION: u64 = 3;
/// Scope-coverage chooser: the opaque id is the node index in the immutable scope field.
pub const TAG_REPRESENT: u64 = 4;
/// Experience reset chooser: the opaque id is 0 (this scope) or 1 (all scopes).
pub const TAG_EXPERIENCE_RESET: u64 = 5;
/// Map cell item key tag (`browse.map`); the low bits are the cell ordinal.
pub const TAG_MAP: u64 = 6;
/// Experience-map cell item key tag (`browse.experience_map`); the low bits are the ordinal.
pub const TAG_EXPERIENCE_MAP: u64 = 7;
/// Explicit map-source chooser item key tag (`map.source`); low bits: 0 content, 1 experience.
pub const TAG_MAP_SOURCE: u64 = 8;
/// Onboarding chooser item key tag (`onboarding.start` and the tutorial); low bits: option id.
pub const TAG_ONBOARDING: u64 = 9;

/// Data effects an extension or native source returns after a validated action (ADR-0034 section
/// 2.3, section 2.9). The Reader executes them; no source code runs on the Reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChooserEffect {
    /// Move to the notification's application/window when it is still alive.
    MoveTo {
        app: Arc<str>,
        window: Option<NodeKey>,
    },
    /// Copy plain text through the M15 clipboard path.
    CopyText(Arc<str>),
    /// Say plain text.
    Speak(Arc<str>),
    /// Jump the review cursor to a validated graph/coverage target (ADR-0036 §4.1). The Reader
    /// revalidates the target and speaks the destination through normal review presentation.
    JumpTo { target: crate::review::JumpTarget },
    /// Run one explicit core command after command-table and context validation (ADR-0039 §3.3,
    /// L6): the suggestion chooser's validated Enter path.
    RunCommand { command: gorca_input_api::CmdId },
}

/// Encode a source tag and a small id into an opaque key.
pub fn tagged_key(tag: u64, id: u64) -> ItemKey {
    let mask = (1u64 << KEY_TAG_SHIFT) - 1;
    ItemKey::Opaque(((tag & 0xff) << KEY_TAG_SHIFT) | (id & mask))
}

/// Decode `(tag, id)` from an opaque key.
pub fn key_tag(key: ItemKey) -> Option<(u64, u64)> {
    let ItemKey::Opaque(raw) = key else {
        return None;
    };
    let mask = (1u64 << KEY_TAG_SHIFT) - 1;
    Some((raw >> KEY_TAG_SHIFT, raw & mask))
}

/// A folded filter query (see [`super::fold::filter_fold`]).
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct FoldedFilter(Arc<str>);

impl FoldedFilter {
    pub fn new(folded: impl Into<Arc<str>>) -> Self {
        Self(folded.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One page returned by a source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Page {
    pub items: Arc<[ChooserItem]>,
    pub total: Option<usize>,
    pub more: bool,
}

impl Page {
    pub fn new(items: Vec<ChooserItem>, total: Option<usize>, more: bool) -> Self {
        Self {
            items: items.into(),
            total,
            more,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Result of a synchronous source page call (ADR-0034 §2.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PageResult {
    Ready(Page),
    Pending,
}

/// Why an asynchronous page request did not produce a page.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PageError {
    Timeout,
    Unavailable,
    Malformed,
}

impl PageError {
    pub fn as_str(self) -> &'static str {
        match self {
            PageError::Timeout => "timeout",
            PageError::Unavailable => "unavailable",
            PageError::Malformed => "malformed",
        }
    }
}

/// Answer of an asynchronous source page request, the only message shape the Reader accepts for
/// pages (ADR-0034 §2.3, §2.9).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChooserPageMsg {
    pub id: ChooserId,
    pub generation: u32,
    pub req: u64,
    pub result: Result<Page, PageError>,
}

/// A receiver for asynchronous page answers.
pub trait ChooserPageListener: Send + Sync {
    fn page(&self, msg: ChooserPageMsg);
}

impl<F: Fn(ChooserPageMsg) + Send + Sync> ChooserPageListener for F {
    fn page(&self, msg: ChooserPageMsg) {
        self(msg);
    }
}

/// A debug-printable handle around an installed page listener (the `Reader` derives `Debug`).
#[derive(Clone)]
pub struct ChooserListenerHandle(Arc<dyn ChooserPageListener>);

impl ChooserListenerHandle {
    pub fn new(listener: Arc<dyn ChooserPageListener>) -> Self {
        Self(listener)
    }

    pub fn arc(&self) -> Arc<dyn ChooserPageListener> {
        Arc::clone(&self.0)
    }

    pub fn page(&self, msg: ChooserPageMsg) {
        self.0.page(msg);
    }
}

impl fmt::Debug for ChooserListenerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChooserListenerHandle")
    }
}

/// The runtime's bounded-channel listener: page answers are messages to the Reader actor.
#[derive(Debug)]
pub struct ChannelChooserListener {
    tx: gorca_rt::mpsc::Sender<ChooserPageMsg>,
}

impl ChannelChooserListener {
    pub fn new(tx: gorca_rt::mpsc::Sender<ChooserPageMsg>) -> Self {
        Self { tx }
    }
}

impl ChooserPageListener for ChannelChooserListener {
    fn page(&self, msg: ChooserPageMsg) {
        // The queue is bounded; a full queue means the Reader is behind on stale pages. Dropping
        // is safe because dropping a stale generation never matters; a live answer would be
        // retried by no one, so the queue is sized above realistic bursts (CHOOSER_QUEUE).
        let _ = self.tx.try_send(msg);
    }
}

/// Context handed to [`super::source::ChooserSource::page`] for an asynchronous answer.
#[derive(Clone)]
pub struct ChooserOut {
    pub id: ChooserId,
    pub req: u64,
    pub listener: Option<Arc<dyn ChooserPageListener>>,
}

impl ChooserOut {
    pub fn new(id: ChooserId, req: u64, listener: Option<Arc<dyn ChooserPageListener>>) -> Self {
        Self { id, req, listener }
    }

    /// Deliver a page answer to this request's listener, if one is installed.
    pub fn reply(&self, generation: u32, result: Result<Page, PageError>) {
        if let Some(l) = &self.listener {
            l.page(ChooserPageMsg {
                id: self.id,
                generation,
                req: self.req,
                result,
            });
        }
    }
}

impl fmt::Debug for ChooserOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChooserOut")
            .field("id", &self.id)
            .field("req", &self.req)
            .field("listener", &self.listener.is_some())
            .finish()
    }
}

/// One request the engine made to its source, for tests and diagnostics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageRequest {
    pub req: u64,
    pub cat: usize,
    pub range: Range<usize>,
    pub filter: FoldedFilter,
    pub generation: u32,
}

/// Where the current item's action list is held; returned as a small list so the common case
/// (one or two actions) allocates nothing on the heap.
pub type ActionList = SmallVec<[ChooserAction; 2]>;
