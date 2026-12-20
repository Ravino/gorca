// SPDX-License-Identifier: GPL-3.0-or-later
//! Speech-history and find-history chooser sources (ADR-0034 §2.3, §2.5).

use std::sync::Arc;

use gorca_i18n::MsgId as M;
use gorca_model::Utterance;

use super::{ListEntry, ListSource};
use crate::chooser::source::ChooserSource;
use crate::chooser::types::{
    ActionList, CatId, Category, ChooserAction, ChooserItem, ChooserTitle, ItemKey,
    TAG_FIND_HISTORY, TAG_SPEECH_HISTORY, tagged_key,
};

fn category(id: u32, msg: M) -> Category {
    Category::new(CatId(id), ChooserTitle::Catalog(msg))
}

fn utterance_text(u: &Utterance) -> String {
    u.segments
        .iter()
        .map(|s| s.text.as_ref())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The speech history ring as a chooser source, newest last. The caller passes only visible
/// utterances (typing/key echo excluded by `Reader::after_message`, sensitive entries excluded by
/// `SpeechHistory::visible_items`).
#[derive(Clone, Debug)]
pub struct SpeechHistorySource {
    inner: ListSource,
}

impl SpeechHistorySource {
    pub fn new(entries: &[Utterance]) -> Self {
        let mut list = Vec::with_capacity(entries.len());
        for (i, u) in entries.iter().enumerate() {
            let text = utterance_text(u);
            let mut item = ChooserItem::new(text, tagged_key(TAG_SPEECH_HISTORY, i as u64));
            if let Some(lang) = u.segments.first().and_then(gorca_model::Segment::lang) {
                item = item.with_lang(lang);
            }
            list.push(ListEntry::new(item, [ChooserAction::Activate]));
        }
        let categories = vec![category(0, M::ChooserCategoryHistory)];
        Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::ChooserTitleSpeechHistory),
                categories,
                vec![list],
            ),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.entries(0).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl ChooserSource for SpeechHistorySource {
    fn title(&self) -> ChooserTitle {
        self.inner.title()
    }

    fn categories(&self) -> Arc<[Category]> {
        self.inner.categories()
    }

    fn count(&self, cat: usize, filter: &crate::chooser::types::FoldedFilter) -> Option<usize> {
        self.inner.count(cat, filter)
    }

    fn page(
        &mut self,
        cat: usize,
        range: std::ops::Range<usize>,
        filter: crate::chooser::types::FoldedFilter,
        generation: u32,
        out: &crate::chooser::types::ChooserOut,
    ) -> crate::chooser::types::PageResult {
        self.inner.page(cat, range, filter, generation, out)
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.inner.actions(item)
    }
}

/// Previous find queries of this run, newest last.
#[derive(Clone, Debug)]
pub struct FindHistorySource {
    inner: ListSource,
}

impl FindHistorySource {
    pub fn new(queries: &[String]) -> Self {
        let list: Vec<ListEntry> = queries
            .iter()
            .enumerate()
            .filter(|(_, q)| !q.is_empty())
            .map(|(i, q)| {
                let item = ChooserItem::new(
                    Arc::<str>::from(q.as_str()),
                    tagged_key(TAG_FIND_HISTORY, i as u64),
                );
                ListEntry::new(item, [ChooserAction::Activate])
            })
            .collect();
        let categories = vec![category(0, M::ChooserCategoryHistory)];
        Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::ChooserTitleFindHistory),
                categories,
                vec![list],
            ),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.entries(0).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The query of an item's key, for the find provider.
    pub fn query(&self, key: ItemKey) -> Option<&str> {
        let (tag, id) = crate::chooser::types::key_tag(key)?;
        if tag != TAG_FIND_HISTORY {
            return None;
        }
        let index = usize::try_from(id).ok()?;
        self.inner
            .entries(0)
            .get(index)
            .map(|e| e.item.label.as_ref())
    }
}

impl ChooserSource for FindHistorySource {
    fn title(&self) -> ChooserTitle {
        self.inner.title()
    }

    fn categories(&self) -> Arc<[Category]> {
        self.inner.categories()
    }

    fn count(&self, cat: usize, filter: &crate::chooser::types::FoldedFilter) -> Option<usize> {
        self.inner.count(cat, filter)
    }

    fn page(
        &mut self,
        cat: usize,
        range: std::ops::Range<usize>,
        filter: crate::chooser::types::FoldedFilter,
        generation: u32,
        out: &crate::chooser::types::ChooserOut,
    ) -> crate::chooser::types::PageResult {
        self.inner.page(cat, range, filter, generation, out)
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.inner.actions(item)
    }
}

/// Keep the last `cap` queries, newest last, without consecutive duplicates (in-memory only).
pub fn record_query(queries: &mut Vec<String>, query: &str, cap: usize) {
    if query.is_empty() || queries.last().is_some_and(|last| last == query) {
        return;
    }
    if queries.len() >= cap {
        let drop = queries.len().saturating_add(1) - cap;
        queries.drain(..drop);
    }
    queries.push(query.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chooser::types::{FoldedFilter, ItemKey};
    use gorca_model::{Epoch, Prio, Segment, SegmentKind, UttId};

    fn utterance(text: &str) -> Utterance {
        Utterance {
            id: UttId(1),
            segments: vec![Segment::new(Arc::from(text), SegmentKind::Said)].into(),
            lang: None,
            epoch: Epoch(1),
            prio: Prio::Message,
            may_refine: false,
            survives_focus_change: false,
            ttl_secs: 0,
            refines: None,
        }
    }

    #[test]
    fn speech_history_is_newest_last_and_activates() {
        let mut s = SpeechHistorySource::new(&[utterance("one"), utterance("two")]);
        assert_eq!(s.len(), 2);
        let out = crate::chooser::types::ChooserOut::new(crate::mode::ChooserId(1), 1, None);
        let Some(crate::chooser::types::PageResult::Ready(page)) =
            Some(s.page(0, 0..64, FoldedFilter::default(), 1, &out))
        else {
            panic!("page expected")
        };
        let labels: Vec<&str> = page.items.iter().map(|i| i.label.as_ref()).collect();
        assert_eq!(labels, ["one", "two"]);
        assert_eq!(
            s.actions(&page.items[0]).as_slice(),
            [ChooserAction::Activate]
        );
        let _ = ItemKey::Opaque(0);
    }

    #[test]
    fn find_history_filters_and_keeps_query_for_action() {
        let mut queries = Vec::new();
        record_query(&mut queries, "alpha", 100);
        record_query(&mut queries, "alpha", 100);
        record_query(&mut queries, "beta", 100);
        assert_eq!(queries, ["alpha", "beta"]);
        let mut s = FindHistorySource::new(&queries);
        let out = crate::chooser::types::ChooserOut::new(crate::mode::ChooserId(2), 1, None);
        let Some(crate::chooser::types::PageResult::Ready(page)) =
            Some(s.page(0, 0..64, FoldedFilter::new("bet"), 1, &out))
        else {
            panic!("page expected")
        };
        assert_eq!(page.items.len(), 1);
        assert_eq!(s.query(page.items[0].key), Some("beta"));
        assert_eq!(page.items[0].label.as_ref(), "beta");
    }

    #[test]
    fn recording_respects_the_cap() {
        let mut q = Vec::new();
        for i in 0..5 {
            record_query(&mut q, &format!("q{i}"), 3);
        }
        assert_eq!(q, ["q2", "q3", "q4"]);
    }
}
