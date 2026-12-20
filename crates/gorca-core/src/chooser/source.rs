// SPDX-License-Identifier: GPL-3.0-or-later
//! The chooser source trait and the registry that owns named sources (ADR-0034 §2.3, §2.9).

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use super::types::{
    ActionList, Category, ChooserEffect, ChooserItem, ChooserOut, ChooserTitle, FoldedFilter,
    PageResult,
};

/// One list source (built in the core, in a native extension, or behind the extension port).
///
/// A source never mutates core state: it returns pages and actions, and the engine applies an
/// action only after the mode closed and the item validated.
pub trait ChooserSource: Send {
    fn title(&self) -> ChooserTitle;
    fn categories(&self) -> Arc<[Category]>;
    /// Number of items in `cat` under `filter`; `None` when the source cannot answer without
    /// building its key list asynchronously.
    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize>;
    /// Produce one page. A source that may be slow returns [`PageResult::Pending`] and answers
    /// later through the [`ChooserOut`] listener.
    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult;
    /// Actions of `item`, default first and secondary second.
    fn actions(&self, item: &ChooserItem) -> ActionList;
    /// Validate the item against the live source state before the mode closes (CH-A4).
    fn validate(&self, _item: &ChooserItem) -> bool {
        true
    }
    /// Apply a validated action after the mode closes and return data effects for the Reader.
    /// The default does nothing (the engine's built-in actions are handled by the Reader).
    fn act(
        &mut self,
        _item: &ChooserItem,
        _action: super::types::ChooserAction,
        _secondary: bool,
    ) -> Vec<ChooserEffect> {
        Vec::new()
    }
}

type Factory = Arc<dyn Fn() -> Box<dyn ChooserSource> + Send + Sync>;

/// Named source factories. Built-in sources that need Reader state are constructed directly;
/// this registry is for sources registered by name (native extensions and the extension port).
#[derive(Clone, Default)]
pub struct ChooserRegistry {
    factories: HashMap<String, Factory>,
}

impl fmt::Debug for ChooserRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&str> = self.factories.keys().map(String::as_str).collect();
        names.sort_unstable();
        f.debug_struct("ChooserRegistry")
            .field("sources", &names)
            .finish()
    }
}

impl ChooserRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register (or replace) a named source factory.
    pub fn register<F>(&mut self, name: &str, factory: F)
    where
        F: Fn() -> Box<dyn ChooserSource> + Send + Sync + 'static,
    {
        self.factories.insert(name.to_owned(), Arc::new(factory));
    }

    /// Remove a source (for example when its extension unloads).
    pub fn remove(&mut self, name: &str) -> bool {
        self.factories.remove(name).is_some()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.factories.contains_key(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.factories.keys().map(String::as_str)
    }

    /// Instantiate a source by name.
    pub fn open(&self, name: &str) -> Option<Box<dyn ChooserSource>> {
        self.factories.get(name).map(|f| f())
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;
    use std::sync::Arc;

    use super::*;
    use crate::chooser::types::{
        CatId, Category, ChooserItem, ChooserOut, ChooserTitle, FoldedFilter, ItemKey, Page,
        PageResult,
    };

    struct Empty;

    impl ChooserSource for Empty {
        fn title(&self) -> ChooserTitle {
            ChooserTitle::text("empty", None)
        }

        fn categories(&self) -> Arc<[Category]> {
            vec![Category::new(CatId(0), ChooserTitle::text("all", None))].into()
        }

        fn count(&self, _cat: usize, _filter: &FoldedFilter) -> Option<usize> {
            Some(0)
        }

        fn page(
            &mut self,
            _cat: usize,
            _range: Range<usize>,
            _filter: FoldedFilter,
            _gen: u32,
            _out: &ChooserOut,
        ) -> PageResult {
            PageResult::Ready(Page::new(Vec::new(), Some(0), false))
        }

        fn actions(&self, item: &ChooserItem) -> ActionList {
            let _ = item;
            ActionList::new()
        }
    }

    #[test]
    fn registry_opens_and_removes_sources_by_name() {
        let mut r = ChooserRegistry::new();
        assert!(!r.contains("empty"));
        r.register("empty", || Box::new(Empty));
        assert!(r.contains("empty"));
        assert!(r.names().any(|n| n == "empty"));
        let source = r.open("empty");
        assert!(source.is_some_and(|s| s.categories().len() == 1));
        assert!(r.remove("empty"));
        assert!(r.open("empty").is_none());
        let _ = ItemKey::Opaque(0);
    }
}
