// SPDX-License-Identifier: GPL-3.0-or-later
//! Content-map chooser source (ADR-0039 §5.3): non-empty SOM cells in row-major order with
//! labels resolved live from the current document/mirror (never stored in the map snapshot),
//! and Enter jumping to the first valid member through the existing `JumpTo` effect.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use gorca_doc::web::{DocRead, WebDoc};
use gorca_i18n::{MsgId as M, msg};
use gorca_model::{DocId, Lookup};

use super::{ListEntry, ListSource};
use crate::browse::present::element_label;
use crate::chooser::source::ChooserSource;
use crate::chooser::types::{
    ActionList, CatId, Category, ChooserAction, ChooserEffect, ChooserItem, ChooserOut,
    ChooserTitle, FoldedFilter, PageResult, TAG_MAP, key_tag, tagged_key,
};
use crate::directory::MirrorDirectory;
use crate::map::MapSnapshot;
use crate::present::entry_of;
use crate::present::node::is_secret;
use crate::representation::ScopeNodeRef;
use crate::review::cursor::ReviewNode;
use crate::review::zone::role_word;
use crate::speakable;

pub(crate) const MAX_TERMS: usize = 4;
/// Bound Reader-lane work when opening the chooser: inspect at most this many cells and this
/// many members per cell (targets/labels are resolved live; secrets and stale members skipped).
pub(crate) const MAX_MAP_CELLS: usize = 256;
pub(crate) const MAX_CELL_MEMBERS: usize = 128;
const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "from", "are", "was", "were", "into", "your",
    "это", "для", "как", "что", "при", "или", "его", "она", "они", "все",
];

struct MapCellView {
    target: ScopeNodeRef,
}

impl std::fmt::Debug for MapCellView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapCellView")
            .field("node", &self.target.node)
            .finish_non_exhaustive()
    }
}

/// Live chooser source over one immutable map generation.
pub struct MapSource {
    inner: ListSource,
    cells: Vec<MapCellView>,
    dir: Arc<MirrorDirectory>,
    doc: Option<(DocId, DocRead)>,
}

impl std::fmt::Debug for MapSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MapSource")
            .field("cells", &self.cells.len())
            .field("scope", &self.doc.as_ref().map(|(doc, _)| *doc))
            .finish_non_exhaustive()
    }
}

pub(crate) struct LiveMember {
    pub(crate) target: ScopeNodeRef,
    pub(crate) role: String,
    pub(crate) label: String,
}

impl MapSource {
    /// Build the chooser items and live labels from one snapshot. Returns `None` when no cell
    /// has a valid live member (the caller falls back explicitly).
    #[must_use]
    pub(crate) fn new(
        snapshot: &MapSnapshot,
        dir: Arc<MirrorDirectory>,
        doc: Option<(DocId, DocRead)>,
    ) -> Option<Self> {
        let mut entries = Vec::new();
        let mut cells = Vec::new();
        for cell in snapshot.map().non_empty_cells().take(MAX_MAP_CELLS) {
            let mut members: Vec<LiveMember> = Vec::new();
            let mut first_target = None;
            for &item in snapshot
                .map()
                .cell_members(cell)
                .iter()
                .take(MAX_CELL_MEMBERS)
            {
                let Some(target) = snapshot.target(item) else {
                    continue;
                };
                if let Some(member) = live_member(target, &dir, doc.as_ref()) {
                    if first_target.is_none() {
                        first_target = Some(member.target);
                    }
                    members.push(member);
                }
            }
            let Some(target) = first_target else {
                continue;
            };
            let role = dominant_role(&members);
            let terms = top_terms(members.iter().map(|member| member.label.as_str()));
            let count = u32::try_from(members.len()).unwrap_or(u32::MAX);
            let label = if terms.is_empty() {
                msg!(MapCellLabelRole, n = i64::from(count), role = role.as_str())
            } else {
                let terms_text = terms.join(", ");
                msg!(
                    MapCellLabel,
                    terms = terms_text.as_str(),
                    n = i64::from(count),
                    role = role.as_str()
                )
            };
            let ordinal = u64::try_from(entries.len()).unwrap_or(u64::MAX);
            let item = ChooserItem::new(Arc::<str>::from(label), tagged_key(TAG_MAP, ordinal));
            entries.push(ListEntry::new(
                item,
                [ChooserAction::Move, ChooserAction::Move],
            ));
            cells.push(MapCellView { target });
        }
        if entries.is_empty() {
            return None;
        }
        let categories = vec![Category::new(
            CatId(0),
            ChooserTitle::Catalog(M::ChooserCategoryMap),
        )];
        Some(Self {
            inner: ListSource::new(
                ChooserTitle::Catalog(M::ChooserTitleMap),
                categories,
                vec![entries],
            ),
            cells,
            dir,
            doc,
        })
    }

    fn target_of(&self, item: &ChooserItem) -> Option<ScopeNodeRef> {
        let (tag, raw) = key_tag(item.key)?;
        if tag != TAG_MAP {
            return None;
        }
        let index = usize::try_from(raw).ok()?;
        let target = self.cells.get(index)?.target;
        if target_is_valid(target, &self.dir, self.doc.as_ref()) {
            Some(target)
        } else {
            None
        }
    }
}

pub(crate) fn target_is_valid(
    target: ScopeNodeRef,
    dir: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> bool {
    match target.node {
        ReviewNode::Doc { doc: doc_id, node } => {
            let Some((source_doc, read)) = doc else {
                return false;
            };
            if *source_doc != doc_id {
                return false;
            }
            read.with(|d| {
                let Some(view) = d.node(node) else {
                    return false;
                };
                !speakable::secret(d, node) && !speakable::node_is_secret(&view)
            })
        }
        ReviewNode::Node(k) => match dir.view(k) {
            Lookup::Hit(v) => !is_secret(&entry_of(&v.snap), &v.snap),
            Lookup::Miss | Lookup::Gone => false,
        },
        ReviewNode::Desktop => false,
    }
}

pub(crate) fn live_member(
    target: ScopeNodeRef,
    dir: &MirrorDirectory,
    doc: Option<&(DocId, DocRead)>,
) -> Option<LiveMember> {
    match target.node {
        ReviewNode::Doc { doc: doc_id, node } => {
            let (source_doc, read) = doc?;
            if *source_doc != doc_id {
                return None;
            }
            read.with(|d| {
                let view = d.node(node)?;
                if speakable::secret(d, node) || speakable::node_is_secret(&view) {
                    return None;
                }
                let role = role_of_doc(d, node);
                let label = element_label(d, node).to_string();
                Some(LiveMember {
                    target,
                    role,
                    label,
                })
            })
        }
        ReviewNode::Node(k) => match dir.view(k) {
            Lookup::Hit(v) => {
                let entry = entry_of(&v.snap);
                if is_secret(&entry, &v.snap) {
                    return None;
                }
                let role = role_word(&v.snap, false).to_owned();
                let name = entry.name.as_deref().unwrap_or("").trim();
                let label = if name.is_empty() {
                    role.clone()
                } else {
                    name.to_owned()
                };
                Some(LiveMember {
                    target,
                    role,
                    label,
                })
            }
            Lookup::Miss | Lookup::Gone => None,
        },
        ReviewNode::Desktop => None,
    }
}

pub(crate) fn role_of_doc(d: &WebDoc, node: gorca_model::DocNodeId) -> String {
    let Some(view) = d.node(node) else {
        return gorca_i18n::t(M::WordObject).to_owned();
    };
    view.sem_ref()
        .and_then(|entry| gorca_present::role_word_of(entry, true))
        .map_or_else(|| gorca_i18n::t(M::WordObject), gorca_i18n::t)
        .to_owned()
}

pub(crate) fn dominant_role(members: &[LiveMember]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for member in members {
        *counts.entry(member.role.as_str()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by(|(role_a, count_a), (role_b, count_b)| {
            count_a.cmp(count_b).then_with(|| role_b.cmp(role_a))
        })
        .map_or_else(
            || gorca_i18n::t(M::WordObject).to_owned(),
            |(role, _)| role.to_owned(),
        )
}

pub(crate) fn top_terms<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for label in labels {
        for word in label.split(|c: char| !c.is_alphanumeric()) {
            if word.chars().count() < 3 || !word.chars().any(char::is_alphabetic) {
                continue;
            }
            let lower = word.to_lowercase();
            if STOP_WORDS.contains(&lower.as_str()) {
                continue;
            }
            *counts.entry(lower).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|(word_a, count_a), (word_b, count_b)| {
        count_b.cmp(count_a).then_with(|| word_a.cmp(word_b))
    });
    ranked
        .into_iter()
        .take(MAX_TERMS)
        .map(|(word, _)| word)
        .collect()
}

impl ChooserSource for MapSource {
    fn title(&self) -> ChooserTitle {
        self.inner.title()
    }

    fn categories(&self) -> Arc<[Category]> {
        self.inner.categories()
    }

    fn count(&self, cat: usize, filter: &FoldedFilter) -> Option<usize> {
        self.inner.count(cat, filter)
    }

    fn page(
        &mut self,
        cat: usize,
        range: Range<usize>,
        filter: FoldedFilter,
        generation: u32,
        out: &ChooserOut,
    ) -> PageResult {
        self.inner.page(cat, range, filter, generation, out)
    }

    fn actions(&self, item: &ChooserItem) -> ActionList {
        self.inner.actions(item)
    }

    fn validate(&self, item: &ChooserItem) -> bool {
        self.target_of(item).is_some()
    }

    fn act(
        &mut self,
        item: &ChooserItem,
        action: ChooserAction,
        secondary: bool,
    ) -> Vec<ChooserEffect> {
        if secondary || action != ChooserAction::Move {
            return Vec::new();
        }
        let Some(target) = self.target_of(item) else {
            return Vec::new();
        };
        vec![ChooserEffect::JumpTo {
            target: target.jump_target(),
        }]
    }
}
