// SPDX-License-Identifier: GPL-3.0-or-later
//! The in-reader chooser (ADR-0034 §2.3, §2.8–2.10): state machine, sources, presentation,
//! extension port and the built-in command-list, speech-history and find-history sources.

pub mod engine;
pub mod ext;
pub mod fold;
pub mod present;
pub mod reader;
#[cfg(test)]
mod s6;
pub mod source;
pub mod sources;
pub mod types;

pub use engine::{Chooser, ChooserEvent, ChooserNav, ChooserPhase, ChooserSummary, StaticSource};
pub use fold::{filter_fold, folded_filter};
pub use present::{EntryText, ListPresentation, ListReport, present_entry};
pub use source::{ChooserRegistry, ChooserSource};
pub use types::{
    ActionList, COLD_FILTER_ITEMS, CatId, Category, ChannelChooserListener, ChooserAction,
    ChooserEffect, ChooserItem, ChooserListenerHandle, ChooserOut, ChooserPageListener,
    ChooserPageMsg, ChooserTitle, EXT_PAGE_DEADLINE, FILTER_CHECK_EVERY, FoldedFilter, ItemKey,
    ItemState, MAX_CHOOSER_TITLE_CHARS, MAX_EXT_PAGE_BYTES, MAX_EXT_PAGE_ITEMS, PAGE_ITEMS,
    PREFETCH_MARGIN, Page, PageError, PageRequest, PageResult, TAG_COMMAND, TAG_EXPERIENCE_MAP,
    TAG_EXPERIENCE_RESET, TAG_FIND_HISTORY, TAG_MAP, TAG_MAP_SOURCE, TAG_NOTIFICATION,
    TAG_REPRESENT, TAG_SPEECH_HISTORY, key_tag, tagged_key,
};
